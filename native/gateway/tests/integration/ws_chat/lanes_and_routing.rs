use super::*;

#[cfg(unix)]
#[tokio::test]
async fn native_question_replays_after_restart_and_answer_is_idempotent() {
    let mut gateway = Gateway::start_native();
    let path = "/ws/chat?session=native";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"ask","clientMsgId":"ask-1"}"#,
    )
    .await;
    let turn = until(&mut socket, "stream_start").await;
    let question = until(&mut socket, "user_input_required").await;
    assert_eq!(question["turnId"], turn["turnId"]);
    assert_eq!(question["question"], "Which workspace?");
    assert_eq!(question["options"], serde_json::json!(["local", "remote"]));
    until(&mut socket, "stream_end").await;
    drop(socket);

    gateway.restart_native();
    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(until(&mut socket, "user_input_required").await, question);
    until(&mut socket, "session_queue").await;

    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"wrong","userInputRequestId":"obsolete"}"#,
    )
    .await;
    assert_eq!(
        native_frame(&mut socket, "error").await["code"],
        "stale_control"
    );
    let answer = serde_json::json!({"type":"user_message","text":"local","clientMsgId":"answer-1",
        "userInputRequestId":question["requestId"]})
    .to_string();
    send_text(&mut socket, &answer).await;
    let resolved = until(&mut socket, "user_input_resolved").await;
    assert_eq!(resolved["requestId"], question["requestId"]);
    until(&mut socket, "stream_end").await;
    send_text(&mut socket, &answer).await;
    assert_eq!(
        native_frame(&mut socket, "chat_msg_meta").await["clientMsgId"],
        "answer-1"
    );
    send_text(&mut socket, r#"{"type":"ping"}"#).await;
    native_frame(&mut socket, "pong").await;

    let mut replay = gateway.connect_with(path, &[]).await;
    let history = until(&mut replay, "chat_history").await;
    let rows = history["messages"].as_array().unwrap();
    assert_eq!(
        rows.iter().filter(|row| row["content"] == "local").count(),
        1
    );
    assert!(!rows.iter().any(|row| row["content"] == "wrong"));
    let settled = until(&mut replay, "user_input_resolved").await;
    assert_eq!(settled["requestId"], question["requestId"]);
    assert_eq!(settled["replay"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn native_question_dismisses_through_http_and_replays_settlement() {
    let gateway = Gateway::start_native();
    let path = "/ws/chat?session=native";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"ask","clientMsgId":"ask-dismiss"}"#,
    )
    .await;
    let question = until(&mut socket, "user_input_required").await;
    until(&mut socket, "stream_end").await;

    let post = |session: &str| {
        let body = serde_json::json!({"requestId":question["requestId"]}).to_string();
        gateway.raw(&format!(
            "POST /api/sessions/{session}/user-input/dismiss HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer gateway-chat-fixture-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ))
    };
    let hidden = post("internal");
    assert!(hidden.starts_with("HTTP/1.1 404"), "{hidden}");
    let response = post("native");
    assert!(response.starts_with("HTTP/1.1 200"), "{response}");
    assert!(
        response.contains(r#""resolution":"dismissed""#),
        "{response}"
    );
    let event = until(&mut socket, "user_input_resolved").await;
    assert_eq!(event["requestId"], question["requestId"]);
    assert_eq!(event["resolution"], "dismissed");
    let response = post("native");
    assert!(response.contains(r#""duplicate":true"#), "{response}");

    let mut replay = gateway.connect_with(path, &[]).await;
    let event = until(&mut replay, "user_input_resolved").await;
    assert_eq!(event["requestId"], question["requestId"]);
    assert_eq!(event["replay"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn native_replay_imports_the_legacy_question_before_accepting_input() {
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    for file in [
        "orchestration.sqlite",
        "orchestration.sqlite-wal",
        "orchestration.sqlite-shm",
    ] {
        if let Err(error) = fs::remove_file(gateway.state.join(file)) {
            assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
        }
    }
    let pending = serde_json::json!({
        "requestId":"old-question","turnId":"old-turn","question":"Reuse the old workspace?",
        "resolved":false,"options":["yes","no"]
    });
    fs::write(
        gateway.state.join("orchestration.json"),
        serde_json::json!({
            "schemaVersion":4,"revision":1,"updatedAt":1,"nextOutboxSequence":1,
            "sessionWorkStateV1":{"native":{"version":7,
                "pendingQuestionJson":pending.to_string(),"activeTurnJson":"null",
                "categoryJson":r#"{"classifyState":"W","userInputSignalTurnId":"old-turn"}"#}},
            "waits":{},"outbox":{},"operations":{},"tasks":{},"sessionSchedules":{}
        })
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();
    let mut socket = gateway.connect_with("/ws/chat?session=native", &[]).await;
    let replay = until(&mut socket, "user_input_required").await;
    assert_eq!(replay["requestId"], pending["requestId"]);
    assert_eq!(replay["question"], pending["question"]);
    until(&mut socket, "session_queue").await;
    send_text(&mut socket, r#"{"type":"user_message","text":"yes","userInputRequestId":"old-question","clientMsgId":"old-answer"}"#).await;
    let settled = until(&mut socket, "user_input_resolved").await;
    assert_eq!(settled["requestId"], "old-question");
    until(&mut socket, "stream_end").await;
}

#[cfg(unix)]
#[tokio::test]
async fn native_task_shell_answer_uses_the_durable_receipt() {
    let mut gateway = Gateway::start_native();
    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"ask","clientMsgId":"ask-1","taskShell":true}"#,
    )
    .await;
    until(&mut socket, "task_shell_routed").await;
    let question = until(&mut socket, "user_input_required").await;
    assert_eq!(question["taskId"], "tsk_bound");
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;

    drop(socket);
    gateway.restart_native();
    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(until(&mut socket, "user_input_required").await, question);
    until(&mut socket, "session_queue").await;

    let answer = serde_json::json!({"type":"user_message","text":"local","clientMsgId":"shell-answer",
        "taskShell":true,"taskId":"tsk_bound","turnId":question["turnId"],
        "userInputRequestId":question["requestId"]});
    let mut obsolete = answer.clone();
    obsolete["turnId"] = serde_json::json!("obsolete");
    send_text(&mut socket, &obsolete.to_string()).await;
    assert_eq!(
        native_frame(&mut socket, "error").await["code"],
        "stale_control"
    );
    send_text(&mut socket, &answer.to_string()).await;
    let settled = until(&mut socket, "user_input_resolved").await;
    assert_eq!(settled["requestId"], question["requestId"]);
    let receipt = until(&mut socket, "task_shell_routed").await;
    assert_eq!(receipt["decision"], "answer");
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;
    send_text(&mut socket, &answer.to_string()).await;
    assert_eq!(until(&mut socket, "task_shell_routed").await, receipt);
}

#[cfg(unix)]
#[tokio::test]
async fn native_task_shell_claims_new_work_and_fences_parked_resident() {
    let gateway = Gateway::start_native();
    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    until(&mut socket, "session_queue").await;

    let hold = r#"{"type":"user_message","taskShell":true,"clientMsgId":"bound-1","text":"hold"}"#;
    send_text(&mut socket, hold).await;
    let routed = until(&mut socket, "task_shell_routed").await;
    assert_eq!(routed["decision"], "continue");
    assert_eq!(routed["taskId"], "tsk_bound");
    let turn = until(&mut socket, "stream_start").await["turnId"].clone();
    until(&mut socket, "stream_event").await;
    gateway.assert_native_process_tree();

    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"bound-2","text":"second"}"#,
    )
    .await;
    let queued_routed = until(&mut socket, "task_shell_routed").await;
    assert_eq!(queued_routed["decision"], "queued");
    // The live socket must immediately receive the updated FIFO `session_queue`
    // without needing a page refresh / reconnect.
    let live_queue = until(&mut socket, "session_queue").await;
    assert_eq!(live_queue["event"], "queued");
    assert_eq!(live_queue["queued"], Value::Bool(true));
    assert_eq!(live_queue["queuePosition"], 1);
    assert_eq!(live_queue["clientMsgId"], queued_routed["receiptId"]);
    assert_eq!(live_queue["items"].as_array().unwrap().len(), 1);
    assert_eq!(live_queue["items"][0]["text"], "second");
    assert_eq!(
        live_queue["items"][0]["clientMsgId"],
        queued_routed["receiptId"]
    );
    drop(socket);
    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(until(&mut socket, "system").await["turnId"], turn);
    until(&mut socket, "session_queue").await;

    let cancel = serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"bound-cancel","turnId":turn}).to_string();
    send_text(&mut socket, &cancel).await;
    assert_eq!(
        until(&mut socket, "task_shell_routed").await["decision"],
        "cancel"
    );
    let resumed = until(&mut socket, "stream_start").await;
    assert_ne!(resumed["turnId"], turn);
    until(&mut socket, "result").await;
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;

    send_text(&mut socket, hold).await;
    assert_eq!(until(&mut socket, "task_shell_routed").await, routed);
    // An idempotent replay must never launch a second copy of the old prompt.
    send_text(&mut socket, r#"{"type":"ping"}"#).await;
    assert_eq!(native_frame(&mut socket, "pong").await["type"], "pong");
    drop(socket);
    let mut socket = gateway.connect_with(path, &[]).await;
    let history = until(&mut socket, "chat_history").await;
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(
        messages.iter().filter(|row| row["role"] == "user").count(),
        2
    );
    assert!(messages.iter().any(|row| row["cancelled"] == true));
    assert!(messages.iter().any(|row| row["content"] == "首次回复"));
    for row in messages {
        assert_eq!(row["taskId"], "tsk_bound");
        assert!(row["deliveryId"].is_string());
    }
    let mut tasks = multicc_core::task_store::TaskStore::open(
        gateway.state.join("task-shells.sqlite").to_str().unwrap(),
    )
    .unwrap();
    assert!(tasks
        .writer_lease_assert_empty(&serde_json::json!({"workspaceId":"ws_bound"}))
        .unwrap_err()
        .contains("workspace_writer_active"));
    let lease = tasks
        .run(r#"{"op":"get","kind":"workspace:lease","id":"ws_bound"}"#)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&lease).unwrap()["state"],
        "parked"
    );
    for (id, expected) in [(&turn, "cancelled"), (&resumed["turnId"], "succeeded")] {
        let request = serde_json::json!({"op":"get","kind":"task-first:run-result","id":id});
        let result: Value =
            serde_json::from_str(&tasks.run(&request.to_string()).unwrap()).unwrap();
        assert_eq!(result["taskId"], "tsk_bound");
        assert_eq!(result["outcome"], expected);
        assert_eq!(result["evidencePersisted"], true);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn native_task_shell_routes_configured_provider_without_child_credentials() {
    use axum::{body::Body, http::HeaderMap, routing::post, Router};
    const KEY: &str = "fixture-unshared-api-key";
    let app = Router::new().route(
        "/fixture/v1/messages",
        post(|headers: HeaderMap, body: String| async move {
            assert_eq!(headers["x-api-key"], KEY);
            assert!(!headers.contains_key("authorization"));
            assert_eq!(
                serde_json::from_str::<Value>(&body).unwrap()["model"],
                "fixture-model"
            );
            let chunks = [
                &b"{\"echo\":\"fixture-unshared-"[..],
                &b"api-key\",\"text\":\"\xe4"[..],
                &b"\xb8\xad\xe6\x96\x87\"}"[..],
            ];
            let frames = futures_util::stream::iter(chunks.map(|bytes| {
                Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(bytes))
            }));
            (
                [("content-type", "application/json")],
                Body::from_stream(frames),
            )
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["provider"] = Value::from("provider-fixture");
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([{
            "id":"provider-fixture","name":"隔离线路","appType":"claude","settingsConfig":{"env":{
                "ANTHROPIC_BASE_URL":format!("http://{endpoint}/fixture"),"ANTHROPIC_API_KEY":KEY,
                "ANTHROPIC_DEFAULT_SONNET_MODEL":"fixture-model"
            }}
        }])
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(&mut socket, r#"{"type":"user_message","taskShell":true,"clientMsgId":"provider-1","text":"provider-test"}"#).await;
    native_frame(&mut socket, "task_shell_routed").await;
    native_frame(&mut socket, "chat_msg_meta").await;
    let running = native_frame(&mut socket, "notify").await;
    assert_eq!(running["state"], "running");
    assert_eq!(running["taskId"], "tsk_bound");
    let start = native_frame(&mut socket, "stream_start").await;
    let selected = native_frame(&mut socket, "provider_route_event").await;
    assert_eq!(selected["providerId"], "provider-fixture");
    assert_eq!(selected["providerName"], "隔离线路");
    assert_eq!(selected["model"], "fixture-model");
    assert_eq!(selected["turnId"], start["turnId"]);
    let result = until(&mut socket, "result").await;
    assert_eq!(result["providerId"], "provider-fixture");
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;
    let history = fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
    assert!(history.contains("自定义线路"));
    assert!(!history.contains(KEY));
    upstream.abort();
    assert!(upstream.await.unwrap_err().is_cancelled());
}

#[cfg(unix)]
#[tokio::test]
async fn native_planned_task_materializes_before_using_the_selected_provider() {
    use axum::{http::HeaderMap, routing::post, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const KEY: &str = "fixture-unshared-api-key";
    let calls = std::sync::Arc::new(AtomicUsize::new(0));
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let respond = std::sync::Arc::new(tokio::sync::Notify::new());
    let handler_calls = calls.clone();
    let handler_entered = entered.clone();
    let handler_respond = respond.clone();
    let upstream_app = Router::new().route(
        "/fixture/v1/messages",
        post(move |headers: HeaderMap, body: String| {
            let handler_calls = handler_calls.clone();
            let entered = handler_entered.clone();
            let respond = handler_respond.clone();
            async move {
                assert_eq!(headers["x-api-key"], KEY);
                assert_eq!(
                    serde_json::from_str::<Value>(&body).unwrap()["model"],
                    "selected-model"
                );
                handler_calls.fetch_add(1, Ordering::Relaxed);
                entered.notify_one();
                respond.notified().await;
                r#"{"echo":"fixture-unshared-api-key","text":"中文"}"#
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream_app).await.unwrap() });
    let mut gateway = Gateway::start_native_with_path("/usr/bin:/bin");
    gateway.stop_native();
    let repo = gateway.dir.join("project");
    fs::create_dir(&repo).unwrap();
    let repo = repo.canonicalize().unwrap();
    let git = |cwd: &Path, args: &[&str]| {
        let output = Command::new("git")
            .current_dir(cwd)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git(&repo, &["init", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Rust Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    );
    let expected_head = git(&repo, &["rev-parse", "HEAD"]);
    let worktree = repo.join(".multicc-worktrees/bound");
    let ledger = gateway.state.join("task-shells.sqlite");
    let mut tasks = multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
    tasks
        .run(r#"{"op":"remove","kind":"workspace:binding","id":"bound"}"#)
        .unwrap();
    tasks
        .run(r#"{"op":"remove","kind":"workspace:record","id":"ws_bound"}"#)
        .unwrap();
    drop(tasks);
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["workspaceState"] = Value::from("planned");
        bound["worktreePath"] = serde_json::json!(worktree);
        bound["provider"] = Value::from("unselected");
        bound["providerSelection"] = serde_json::json!({"version":1,"mode":"auto","protocol":"anthropic",
            "sticky":true,"candidates":[{"providerId":"unselected","priority":20},{"providerId":"selected","priority":10}]});
    });
    fs::write(
        gateway.state.join("directories.json"),
        serde_json::json!([
        {"id":"fixture-dir","path":repo,"baseBranch":"main"}])
        .to_string(),
    )
    .unwrap();
    fs::write(gateway.state.join("providers.json"), serde_json::json!([
        {"id":"selected","name":"Chosen","appType":"claude","settingsConfig":{"env":{
            "ANTHROPIC_BASE_URL":format!("http://{endpoint}/fixture"),"ANTHROPIC_API_KEY":KEY,
            "ANTHROPIC_DEFAULT_SONNET_MODEL":"selected-model"
        }}},
        {"id":"unselected","name":"Manual fallback","appType":"claude","settingsConfig":{"env":{
            "ANTHROPIC_BASE_URL":format!("http://{endpoint}/wrong"),"ANTHROPIC_API_KEY":"wrong-key",
            "ANTHROPIC_DEFAULT_SONNET_MODEL":"unselected-model"
        }}}
    ]).to_string()).unwrap();
    gateway.restart_native_with_path("/usr/bin:/bin");
    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    let init = native_frame(&mut socket, "system").await;
    assert_eq!(init["providerSelection"]["mode"], "auto");
    until(&mut socket, "session_queue").await;
    assert!(!worktree.exists());
    send_text(&mut socket, r#"{"type":"user_message","taskShell":true,"clientMsgId":"planned-1","text":"provider-test"}"#).await;
    until(&mut socket, "task_shell_routed").await;
    let start = until(&mut socket, "stream_start").await;
    assert_eq!(start["taskId"], "tsk_bound");
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), expected_head);
    assert_eq!(
        git(&worktree, &["branch", "--show-current"]),
        "multicc/bound"
    );
    assert!(git(&repo, &["status", "--porcelain", "--untracked-files=all"]).is_empty());
    let route = until(&mut socket, "provider_route_event").await;
    assert_eq!(route["providerId"], "selected");
    assert_eq!(route["model"], "selected-model");
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    gateway.assert_native_process_tree();
    respond.notify_one();
    assert_eq!(until(&mut socket, "result").await["providerId"], "selected");
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(
        until(&mut socket, "system").await["cwd"],
        serde_json::json!(worktree)
    );
    let page = until(&mut socket, "chat_history").await;
    assert!(page.to_string().contains("自定义线路"));
    assert!(!page.to_string().contains(KEY));
    upstream.abort();
    assert!(upstream.await.unwrap_err().is_cancelled());
}

#[cfg(unix)]
#[tokio::test]
async fn native_reconnect_keeps_distinct_ids_for_legacy_messages() {
    async fn replay_legacy_page() -> Value {
        let gateway = Gateway::start_native();
        let transcript = gateway.state.join("chat_history");
        fs::create_dir(&transcript).unwrap();
        fs::write(
            transcript.join("native.json"),
            r#"[{"role":"user","content":"same","ts":12},{"role":"user","content":"same","ts":12}]"#,
        )
        .unwrap();
        let mut socket = gateway.connect_with("/ws/chat?session=native", &[]).await;
        native_frame(&mut socket, "system").await;
        native_frame(&mut socket, "chat_history").await
    }
    let first = replay_legacy_page().await;
    let messages = first["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert!(messages[0]["id"].as_str().is_some());
    assert_ne!(messages[0]["id"], messages[1]["id"]);

    assert_eq!(replay_legacy_page().await, first);
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agy_cli_accounts_patch_and_default_switch_notify_chat_ws_and_init() {
    let mut gateway = Gateway::start_native();
    // Create a remote relay AGY account in the gateway's HOME.
    let remote = multicc_core::agy_accounts::create_remote_account(
        &gateway.state,
        "借用反重力",
        &serde_json::json!({
            "transport": "relay",
            "relayBaseUrl": "http://127.0.0.1:9/agy-proxy/0123456789abcdef",
            "relayAuthToken": "mcr1.0123456789abcdef.secret8888",
        }),
    )
    .unwrap();
    let borrowed_id = remote["id"].as_str().unwrap().to_owned();

    // Put user session `bound` on `agy` with no pinned account initially.
    mutate_native_records(&gateway, |rows| {
        rows.iter_mut().find(|row| row["id"] == "bound").unwrap()["cli"] = Value::from("agy");
    });
    gateway.restart_native_with_path("/usr/bin:/bin");

    let mut socket = gateway.connect_with("/ws/chat?session=bound", &[]).await;
    let init = native_frame(&mut socket, "system").await;
    assert_eq!(init["cli"], "agy");
    assert!(init["cliAccounts"].is_null());

    // 1) Switching global default AGY account notifies live unpinned AGY session.
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}", gateway.port);
    let act_res = client
        .post(format!("{base}/api/agy/accounts/{borrowed_id}/activate"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(act_res.status(), 200);
    let default_evt = until(&mut socket, "session_configuration_applied").await;
    assert_eq!(default_evt["sessionId"], "bound");
    assert_eq!(default_evt["agyDefaultChanged"], true);

    // 2) PATCHing ONLY cliAccounts publishes session_configuration_applied.
    let patch_res = client
        .patch(format!("{base}/api/sessions/bound"))
        .json(&serde_json::json!({ "cliAccounts": { "agy": borrowed_id } }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);
    let applied_evt = until(&mut socket, "session_configuration_applied").await;
    assert_eq!(applied_evt["sessionId"], "bound");

    // 3) Reconnecting WS sends cliAccounts inside system init.
    let mut socket2 = gateway.connect_with("/ws/chat?session=bound", &[]).await;
    let init2 = native_frame(&mut socket2, "system").await;
    assert_eq!(init2["cli"], "agy");
    assert_eq!(init2["cliAccounts"]["agy"], borrowed_id);
}

#[cfg(unix)]
#[tokio::test]
async fn native_switch_cli_accepts_agy_and_lists_every_canonical_lane() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    add_native_record(
        &gateway,
        serde_json::json!({"id":"switchy","kind":"chat","cli":"claude"}),
    );
    let fake_bin_dir = gateway.state.join("fake-agy-switch-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let fake_agy = fake_bin_dir.join("agy");
    std::fs::write(&fake_agy, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    gateway.restart_native_with_path(&format!("{}:/usr/bin:/bin", fake_bin_dir.display()));

    // The refusal message is the canonical lane table, byte for byte. A
    // hand-written subset (the 12-03 regression kept four ids) fails here.
    let (status, rejected) = native_shell_request(
        &gateway,
        "POST",
        "/api/sessions/switchy/switch-cli",
        serde_json::json!({"cli":"not-a-lane"}),
    );
    assert_eq!(status, 400, "{rejected}");
    assert_eq!(
        rejected["error"],
        format!(
            "cli must be one of: {}",
            multicc_core::cli_switch::SUPPORTED_CHAT_CLIS.join(", ")
        )
    );

    let (status, switched) = native_shell_request(
        &gateway,
        "POST",
        "/api/sessions/switchy/switch-cli",
        serde_json::json!({"cli":"agy"}),
    );
    assert_eq!(status, 200, "{switched}");
    assert_eq!(switched["cli"], "agy");
    assert_eq!(switched["changed"], true);
    assert_eq!(switched["cliAvailability"]["agy"]["available"], true);

    // Switching back exercises `apply`'s source-lane guard and the
    // providerless snapshot for the lane being left.
    let (status, back) = native_shell_request(
        &gateway,
        "POST",
        "/api/sessions/switchy/switch-cli",
        serde_json::json!({"cli":"claude"}),
    );
    assert_eq!(status, 200, "{back}");
    assert_eq!(back["cli"], "claude");

    let saved: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("sessions.json")).unwrap())
            .unwrap();
    let row = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "switchy")
        .unwrap();
    assert_eq!(row["cli"], "claude");
    assert!(row["cliStates"]["agy"].is_object());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_task_shell_executes_agy_and_persists_conversation_id() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-agy-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let fake_agy = fake_bin_dir.join("agy");
    std::fs::write(
        &fake_agy,
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = \"--help\" ]; then\n\
             exit 1\n\
           fi\n\
         done\n\
         printf '{\"event\":\"init\",\"conversation_id\":\"conv_agy_e2e_1\",\"init\":{\"model\":\"gemini-4-neon\"}}\\n'\n\
         printf '{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_e2e_1\",\"step_update\":{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"DONE\",\"text_delta\":\"hello from agy\"}}\\n'\n\
         printf '{\"event\":\"result\",\"conversation_id\":\"conv_agy_e2e_1\",\"result\":{\"status\":\"SUCCESS\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("agy");
        bound["cliSessionId"] = Value::Null;
    });
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    gateway.restart_native_with_path(&path_env);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    let (status, accepted) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"agy-shell-1","text":"ping agy"}),
    );
    assert_eq!(
        status, 200,
        "agy task-shell delivery should succeed: {accepted}"
    );

    let mut saw_text = false;
    let mut saw_result = false;
    let mut seen = Vec::new();
    loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        seen.push(frame.clone());
        match frame["type"].as_str().unwrap_or("") {
            "stream_event"
                if frame["event"]["delta"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("hello from agy")) =>
            {
                saw_text = true;
            }
            "result" => {
                saw_result = true;
            }
            "stream_end" => break,
            _ => {}
        }
    }
    assert!(
        saw_text,
        "expected agy text delta over websocket; seen={seen:#?}"
    );
    assert!(
        saw_result,
        "expected result frame over websocket; seen={seen:#?}"
    );

    // Verify native conversation_id was persisted back to sessions.json.
    let saved = std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap();
    let parsed: Value = serde_json::from_str(&saved).unwrap();
    let rows = parsed["data"].as_array().unwrap();
    let bound = rows.iter().find(|row| row["id"] == "bound").unwrap();
    assert_eq!(bound["cliSessionId"], "conv_agy_e2e_1");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_agy_missing_conversation_recovers_with_checkpoint_and_fresh_session() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-agy-missing-conv-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let captured_prompt = gateway.state.join("agy-recovered-prompt.txt");
    let fake_agy = fake_bin_dir.join("agy");
    std::fs::write(
        &fake_agy,
        format!(
            "#!/bin/sh\n\
             conv=\"\"\n\
             prompt=\"\"\n\
             prev=\"\"\n\
             for arg in \"$@\"; do\n\
               if [ \"$arg\" = \"--help\" ]; then\n\
                 exit 1\n\
               fi\n\
               if [ \"$prev\" = \"--conversation\" ]; then\n\
                 conv=\"$arg\"\n\
                 prev=\"\"\n\
                 continue\n\
               fi\n\
               if [ \"$prev\" = \"-p\" ]; then\n\
                 prompt=\"$arg\"\n\
                 prev=\"\"\n\
                 continue\n\
               fi\n\
               if [ \"$arg\" = \"--conversation\" ] || [ \"$arg\" = \"-p\" ]; then\n\
                 prev=\"$arg\"\n\
               fi\n\
             done\n\
             if [ \"$conv\" = \"conv_agy_stale_1\" ]; then\n\
               printf 'error: conversation \"%s\" not found\\n' \"$conv\" >&2\n\
               printf '{{\"event\":\"result\",\"result\":{{\"status\":\"ERROR\",\"error\":\"conversation \\\"%s\\\" not found\",\"finished_reason\":\"error\"}}}}\\n' \"$conv\"\n\
               exit 1\n\
             fi\n\
             if [ -f \"{cap}.turn1\" ]; then\n\
               printf '%s' \"$prompt\" > \"{cap}\"\n\
               printf '{{\"event\":\"init\",\"conversation_id\":\"conv_agy_recovered_2\",\"init\":{{\"model\":\"gemini-4-neon\"}}}}\\n'\n\
               printf '{{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_recovered_2\",\"step_update\":{{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"DONE\",\"text_delta\":\"recovered fresh answer\"}}}}\\n'\n\
               printf '{{\"event\":\"result\",\"conversation_id\":\"conv_agy_recovered_2\",\"result\":{{\"status\":\"SUCCESS\",\"usage\":{{\"input_tokens\":8,\"output_tokens\":4}}}}}}\\n'\n\
             else\n\
               touch \"{cap}.turn1\"\n\
               printf '{{\"event\":\"init\",\"conversation_id\":\"conv_agy_stale_1\",\"init\":{{\"model\":\"gemini-4-neon\"}}}}\\n'\n\
               printf '{{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_stale_1\",\"step_update\":{{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"DONE\",\"text_delta\":\"remembered prior answer\"}}}}\\n'\n\
               printf '{{\"event\":\"result\",\"conversation_id\":\"conv_agy_stale_1\",\"result\":{{\"status\":\"SUCCESS\",\"usage\":{{\"input_tokens\":5,\"output_tokens\":3}}}}}}\\n'\n\
             fi\n",
            cap = captured_prompt.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("agy");
        bound["cliSessionId"] = Value::Null;
    });
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    gateway.restart_native_with_path(&path_env);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    // Turn 1: establishes `conv_agy_stale_1` and writes prior assistant output to history.
    let (status1, body1) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"agy-stale-turn-1","text":"first prompt"}),
    );
    assert_eq!(status1, 200, "turn 1 should be accepted: {body1}");
    until(&mut socket, "stream_end").await;

    // Turn 2: passes `--conversation conv_agy_stale_1`, receives `conversation "..." not found`,
    // and must auto-recover into `conv_agy_recovered_2` with a bounded checkpoint.
    let (status2, body2) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"agy-stale-turn-2","text":"follow up after switch"}),
    );
    assert_eq!(status2, 200, "turn 2 should be accepted: {body2}");

    let mut saw_warning = false;
    let mut saw_recovered_text = false;
    let mut saw_success_result = false;
    let mut seen = Vec::new();
    loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        seen.push(frame.clone());
        match frame["type"].as_str().unwrap_or("") {
            "system"
                if frame["subtype"] == "warning"
                    && frame["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("Antigravity 原生会话记录")) =>
            {
                saw_warning = true;
            }
            "stream_event"
                if frame["event"]["delta"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("recovered fresh answer")) =>
            {
                saw_recovered_text = true;
            }
            "result" if frame["is_error"] != true => {
                saw_success_result = true;
            }
            "stream_end" => break,
            _ => {}
        }
    }
    assert!(
        saw_warning,
        "expected system warning announcing AGY conversation recovery; seen={seen:#?}"
    );
    assert!(
        saw_recovered_text,
        "expected recovered AGY answer text; seen={seen:#?}"
    );
    assert!(
        saw_success_result,
        "expected successful result after AGY recovery; seen={seen:#?}"
    );

    let retry_prompt = std::fs::read_to_string(&captured_prompt)
        .expect("fresh AGY retry should have captured its prompt");
    assert!(
        retry_prompt.contains("[MultiCC context checkpoint v1]"),
        "expected bounded checkpoint in recovered prompt: {retry_prompt}"
    );
    assert!(
        retry_prompt.contains("remembered prior answer"),
        "expected prior turn content in recovered prompt: {retry_prompt}"
    );
    assert!(
        retry_prompt.contains("follow up after switch"),
        "expected current user message in recovered prompt: {retry_prompt}"
    );

    let saved = std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap();
    let parsed: Value = serde_json::from_str(&saved).unwrap();
    let rows = parsed["data"].as_array().unwrap();
    let bound = rows.iter().find(|row| row["id"] == "bound").unwrap();
    assert_eq!(bound["cliSessionId"], "conv_agy_recovered_2");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_claude_missing_conversation_recovers_with_checkpoint_and_rotated_uuid() {
    let mut gateway = Gateway::start_native();
    let stale_uuid = "14416f6b-517b-462a-9014-de7a117be276";
    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("claude");
        bound["cliSessionId"] = Value::from(stale_uuid);
    });
    let history_path = gateway.state.join("chat_history").join("bound.json");
    std::fs::create_dir_all(history_path.parent().unwrap()).unwrap();
    std::fs::write(
        &history_path,
        serde_json::to_string(&serde_json::json!([
            {"role": "user", "content": "earlier claude question", "ts": 1, "turnId": "t0"},
            {"role": "assistant", "content": "earlier claude answer", "ts": 2, "turnId": "t0"}
        ]))
        .unwrap(),
    )
    .unwrap();
    gateway.restart_native();

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    let (status, body) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"claude-missing-1","text":"missing-resume-test"}),
    );
    assert_eq!(status, 200, "turn should be accepted: {body}");

    let mut saw_warning = false;
    let mut saw_recovered_text = false;
    let mut saw_success_result = false;
    let mut seen = Vec::new();
    loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        seen.push(frame.clone());
        match frame["type"].as_str().unwrap_or("") {
            "system"
                if frame["subtype"] == "warning"
                    && frame["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("Claude 原生会话记录不存在或已失效")) =>
            {
                saw_warning = true;
            }
            "stream_event"
                if frame["event"]["delta"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("已新建 Claude 会话")) =>
            {
                saw_recovered_text = true;
            }
            "result" if frame["is_error"] != true => {
                saw_success_result = true;
            }
            "stream_end" => break,
            _ => {}
        }
    }
    assert!(
        saw_warning,
        "expected Claude recovery warning; seen={seen:#?}"
    );
    assert!(
        saw_recovered_text,
        "expected recovered Claude text; seen={seen:#?}"
    );
    assert!(
        saw_success_result,
        "expected successful Claude result; seen={seen:#?}"
    );

    let recovered_payload = std::fs::read_to_string(gateway.state.join("claude-recovered-prompt"))
        .expect("fresh Claude retry should have captured its prompt");
    assert!(
        recovered_payload.contains("[MultiCC context checkpoint v1]"),
        "expected bounded checkpoint in recovered Claude prompt: {recovered_payload}"
    );
    assert!(
        recovered_payload.contains("earlier claude answer"),
        "expected prior turn content in recovered Claude prompt: {recovered_payload}"
    );

    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap(),
    )
    .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    let rotated = bound["cliSessionId"].as_str().unwrap_or("");
    assert!(!rotated.is_empty(), "expected rotated Claude UUID");
    assert_ne!(rotated, stale_uuid, "stale Claude UUID must be rotated");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_kimi_missing_session_recovers_with_checkpoint_and_fresh_session() {
    use std::os::unix::fs::PermissionsExt;
    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.dir.join("fake-kimi-missing-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let captured_prompt = gateway.dir.join("kimi-recovered-prompt.txt");
    let fake_kimi = fake_bin_dir.join("kimi");
    std::fs::write(
        &fake_kimi,
        format!(
            "#!/bin/sh\n\
             sess=\"\"\n\
             prompt=\"\"\n\
             prev=\"\"\n\
             for arg in \"$@\"; do\n\
               if [ \"$prev\" = \"--session\" ]; then\n\
                 sess=\"$arg\"\n\
                 prev=\"\"\n\
                 continue\n\
               fi\n\
               if [ \"$prev\" = \"-p\" ]; then\n\
                 prompt=\"$arg\"\n\
                 prev=\"\"\n\
                 continue\n\
               fi\n\
               if [ \"$arg\" = \"--session\" ] || [ \"$arg\" = \"-p\" ]; then\n\
                 prev=\"$arg\"\n\
               fi\n\
             done\n\
             if [ \"$sess\" = \"kimi_stale_1\" ]; then\n\
               printf 'Error: Session kimi_stale_1 does not exist\n' >&2\n\
               exit 1\n\
             fi\n\
             if [ -f \"{cap}.turn1\" ]; then\n\
               printf '%s' \"$prompt\" > \"{cap}\"\n\
               printf '{{\"role\":\"meta\",\"type\":\"session.resume_hint\",\"session_id\":\"kimi_recovered_2\"}}\n'\n\
               printf '{{\"role\":\"assistant\",\"content\":\"kimi fresh recovered\"}}\n'\n\
             else\n\
               touch \"{cap}.turn1\"\n\
               printf '{{\"role\":\"meta\",\"type\":\"session.resume_hint\",\"session_id\":\"kimi_stale_1\"}}\n'\n\
               printf '{{\"role\":\"assistant\",\"content\":\"kimi prior answer\"}}\n'\n\
             fi\n",
            cap = captured_prompt.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&fake_kimi, std::fs::Permissions::from_mode(0o755)).unwrap();

    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("kimi");
        bound["cliSessionId"] = Value::Null;
    });
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    gateway.restart_native_with_path(&path_env);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    let (status1, body1) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"kimi-stale-1","text":"first kimi prompt"}),
    );
    assert_eq!(status1, 200, "turn 1 should be accepted: {body1}");
    until(&mut socket, "stream_end").await;

    let (status2, body2) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"kimi-stale-2","text":"follow up kimi"}),
    );
    assert_eq!(status2, 200, "turn 2 should be accepted: {body2}");

    let mut saw_warning = false;
    let mut saw_recovered_text = false;
    let mut saw_success_result = false;
    let mut seen = Vec::new();
    loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        seen.push(frame.clone());
        match frame["type"].as_str().unwrap_or("") {
            "system"
                if frame["subtype"] == "warning"
                    && frame["message"]
                        .as_str()
                        .is_some_and(|m| m.contains("Kimi Code 原生会话记录不存在或已失效")) =>
            {
                saw_warning = true;
            }
            "stream_event"
                if frame["event"]["delta"]["text"]
                    .as_str()
                    .is_some_and(|t| t.contains("kimi fresh recovered")) =>
            {
                saw_recovered_text = true;
            }
            "assistant"
                if frame["message"]["content"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["text"]
                            .as_str()
                            .is_some_and(|t| t.contains("kimi fresh recovered"))
                    })
                }) =>
            {
                saw_recovered_text = true;
            }
            "result" if frame["is_error"] != true => {
                saw_success_result = true;
            }
            "stream_end" => break,
            _ => {}
        }
    }
    assert!(
        saw_warning,
        "expected Kimi recovery warning; seen={seen:#?}"
    );
    assert!(
        saw_recovered_text,
        "expected recovered Kimi text; seen={seen:#?}"
    );
    assert!(
        saw_success_result,
        "expected successful Kimi result; seen={seen:#?}"
    );

    let retry_prompt = std::fs::read_to_string(&captured_prompt)
        .expect("fresh Kimi retry should have captured its prompt");
    assert!(
        retry_prompt.contains("[MultiCC context checkpoint v1]"),
        "expected bounded checkpoint in recovered Kimi prompt: {retry_prompt}"
    );
    assert!(
        retry_prompt.contains("kimi prior answer"),
        "expected prior turn content in recovered Kimi prompt: {retry_prompt}"
    );

    let saved: Value = serde_json::from_str(
        &std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap(),
    )
    .unwrap();
    let bound = saved["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["cliSessionId"], "kimi_recovered_2");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_agy_error_persists_streamed_assistant_output_and_reports_error_status() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-agy-err-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();
    let fake_agy = fake_bin_dir.join("agy");
    std::fs::write(
        &fake_agy,
        "#!/bin/sh\n\
         for arg in \"$@\"; do\n\
           if [ \"$arg\" = \"--help\" ]; then\n\
             exit 1\n\
           fi\n\
         done\n\
         printf '{\"event\":\"init\",\"conversation_id\":\"conv_agy_err_1\",\"init\":{\"model\":\"gemini-4-neon\"}}\\n'\n\
         printf '{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_err_1\",\"step_update\":{\"step_index\":1,\"step_type\":\"agent_response\",\"state\":\"RUNNING\",\"text_delta\":\"before tool \"}}\\n'\n\
         printf '{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_err_1\",\"step_update\":{\"step_index\":2,\"step_type\":\"tool\",\"state\":\"RUNNING\",\"tool_name\":\"read_file\",\"tool_info\":{\"name\":\"read_file\",\"parameters\":{\"Path\":\"/tmp/a.txt\"}}}}\\n'\n\
         printf '{\"event\":\"step_update\",\"conversation_id\":\"conv_agy_err_1\",\"step_update\":{\"step_index\":3,\"step_type\":\"agent_response\",\"state\":\"RUNNING\",\"text_delta\":\"after tool partial output\"}}\\n'\n\
         printf '{\"event\":\"result\",\"conversation_id\":\"conv_agy_err_1\",\"result\":{\"status\":\"ERROR\",\"error\":\"upstream 503 overloaded\"}}\\n'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake_agy, std::fs::Permissions::from_mode(0o755)).unwrap();

    mutate_native_records(&gateway, |rows| {
        let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
        bound["cli"] = Value::from("agy");
        bound["cliSessionId"] = Value::Null;
    });
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());
    gateway.restart_native_with_path(&path_env);

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    let (status, accepted) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"agy-err-1","text":"trigger error after output"}),
    );
    assert_eq!(status, 200, "delivery should be accepted: {accepted}");

    let mut saw_assistant_meta = false;
    loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            continue;
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "chat_msg_meta" && frame["role"] == "assistant" {
            saw_assistant_meta = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_assistant_meta,
        "failed turn with streamed output must persist assistant message and emit chat_msg_meta"
    );

    // 1. Verify persisted chat_history contains both pre-tool and post-tool text + tool call.
    let history_raw =
        std::fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
    let assistant_rows: Vec<Value> = history_raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["role"] == "assistant")
        .collect();
    let last_assistant = assistant_rows
        .last()
        .expect("assistant message must be persisted on error");
    let text = last_assistant["content"].as_str().unwrap_or("");
    assert!(
        text.contains("before tool ") && text.contains("after tool partial output"),
        "expected both pre-tool and post-tool text to be persisted, got: {last_assistant:#}"
    );
    assert_eq!(last_assistant["partial"], true);
    assert_eq!(last_assistant["error"], true);
    assert!(
        last_assistant["tools"]
            .as_array()
            .is_some_and(|tools| !tools.is_empty()),
        "expected streamed tool calls to be persisted, got: {last_assistant:#}"
    );

    // 2. Verify sessions.json taskState records consistent error state.
    let saved = std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap();
    let parsed: Value = serde_json::from_str(&saved).unwrap();
    let bound = parsed["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap();
    assert_eq!(bound["taskState"]["classifyState"], "E");
    assert_eq!(bound["taskState"]["runState"], "error");

    // 3. Verify GET /api/air/tasks/:id includes execution.status == "error".
    let task_id = accepted["taskId"].as_str().unwrap();
    let (detail_status, detail_body) = native_shell_request(
        &gateway,
        "GET",
        &format!("/api/air/tasks/{task_id}"),
        Value::Null,
    );
    assert_eq!(detail_status, 200, "air task detail failed: {detail_body}");
    assert_eq!(
        detail_body["execution"]["status"], "error",
        "air task detail must expose execution.status=error: {detail_body:#}"
    );
    assert_eq!(detail_body["task"]["runState"], "error");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_task_shell_executes_qoder_kimi_commandcode_and_pi() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::start_native();
    let fake_bin_dir = gateway.state.join("fake-multi-cli-bin");
    std::fs::create_dir_all(&fake_bin_dir).unwrap();

    let scripts: &[(&str, &str)] = &[
        (
            "qoderclicn",
            "#!/bin/sh\n\
             printf '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"qoder_sid_1\"}\\n'\n\
             printf '{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hello from qoder\"}]}}\\n'\n\
             printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"hello from qoder\"}\\n'\n",
        ),
        (
            "kimi",
            "#!/bin/sh\n\
             printf '{\"role\":\"meta\",\"type\":\"session.resume_hint\",\"session_id\":\"kimi_sid_1\"}\\n'\n\
             printf '{\"role\":\"assistant\",\"content\":\"hello from kimi\"}\\n'\n",
        ),
        (
            "command-code",
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > \"$HOME/cc-argv.log\"\n\
             printf '{\"event\":{\"type\":\"run_start\",\"sessionId\":\"cc_sid_1\"}}\\n'\n\
             printf '{\"event\":{\"type\":\"text_delta\",\"delta\":\"hello from commandcode\"}}\\n'\n\
             printf '{\"type\":\"result\",\"subtype\":\"success\",\"stopReason\":\"end_turn\",\"usage\":{\"inputTokens\":2,\"outputTokens\":3}}\\n'\n",
        ),
        (
            "pi",
            "#!/bin/sh\n\
             printf '%s\\n' \"$@\" > \"$HOME/pi-argv.log\"\n\
             printf '{\"type\":\"session\",\"id\":\"pi_sid_1\"}\\n'\n\
             printf '{\"type\":\"message_update\",\"assistantMessageEvent\":{\"type\":\"text_delta\",\"delta\":\"hello from pi\"}}\\n'\n\
             printf '{\"type\":\"agent_end\",\"willRetry\":false,\"messages\":[{\"role\":\"assistant\",\"stopReason\":\"end_turn\",\"usage\":{\"input\":1,\"output\":2}}]}\\n'\n",
        ),
    ];
    for (name, body) in scripts {
        let p = fake_bin_dir.join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!("{}:/usr/bin:/bin", fake_bin_dir.display());

    // The third column is the model the session's auto pool selects for that lane.
    // Command Code runs twice: once with a pool candidate (the model must reach
    // the process) and once without (the gateway must not invent one).
    for (idx, (cli, expected_sid, pool_model)) in [
        ("qoder", "qoder_sid_1", None),
        ("kimi", "kimi_sid_1", None),
        (
            "commandcode",
            "cc_sid_1",
            Some("deepseek/deepseek-v4.1-flash"),
        ),
        ("commandcode", "cc_sid_1", None),
        ("pi", "pi_sid_1", None),
    ]
    .iter()
    .enumerate()
    {
        gateway.stop_native();
        mutate_native_records(&gateway, |rows| {
            let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
            bound["cli"] = Value::from(*cli);
            bound["cliSessionId"] = Value::Null;
            // Also verify sessions carrying `subagent` are not rejected.
            bound["subagent"] =
                serde_json::json!({"providerId": "p1", "model": "opus", "inherited": true});
            let record = bound.as_object_mut().unwrap();
            record.remove("providerSelection");
            if let Some(model) = pool_model {
                record.insert(
                    "providerSelection".into(),
                    serde_json::json!({
                        "version": 1,
                        "mode": "auto",
                        "candidates": [{
                            "providerId": "commandcode-native:commandcode",
                            "model": model,
                            "cli": "commandcode",
                            "priority": 1,
                            "enabled": true,
                        }],
                    }),
                );
            }
        });
        gateway.restart_native_with_path(&path_env);

        let mut socket = gateway
            .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
            .await;
        until(&mut socket, "session_queue").await;

        let (status, accepted) = native_shell_request(
            &gateway,
            "POST",
            "/api/task-shells/shell-bound/messages",
            serde_json::json!({"clientMsgId": format!("multi-cli-{idx}"), "text": format!("ping {cli}")}),
        );
        assert_eq!(
            status, 200,
            "{cli} task-shell delivery should succeed: {accepted}"
        );

        let mut saw_result = false;
        loop {
            let Message::Text(raw) = next_data(&mut socket).await else {
                continue;
            };
            let frame: Value = serde_json::from_str(&raw).unwrap();
            if frame["type"] == "result" {
                saw_result = true;
            }
            if frame["type"] == "stream_end" {
                break;
            }
        }
        assert!(saw_result, "{cli}: expected result frame over websocket");

        let saved = std::fs::read_to_string(gateway.state.join("sessions.json")).unwrap();
        let parsed: Value = serde_json::from_str(&saved).unwrap();
        let bound = parsed["data"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "bound")
            .unwrap();
        assert_eq!(bound["cliSessionId"], *expected_sid, "{cli} cliSessionId");

        if *cli == "commandcode" {
            let argv = std::fs::read_to_string(gateway.state.join("cc-argv.log")).unwrap();
            match pool_model {
                Some(model) => assert!(
                    argv.contains(&format!("--model\n{model}\n")),
                    "commandcode argv must carry the pool model {model}: {argv}"
                ),
                None if std::env::var_os("DEEPSEEK_FLASH_MODEL").is_none() => assert!(
                    !argv.contains("--model"),
                    "commandcode argv must not invent a model: {argv}"
                ),
                None => {}
            }
            assert!(
                !argv.contains("deepseek/deepseek-flash\n"),
                "commandcode argv must not fall back to the retired default: {argv}"
            );
        }
    }

    // Verify `pi` received the materialized zero-dependency router extension and
    // that the extension can initialize + list tools from `multicc-gateway router-mcp`.
    let pi_argv = std::fs::read_to_string(gateway.state.join("pi-argv.log")).unwrap();
    assert!(
        pi_argv.contains("--extension"),
        "pi argv missing --extension: {pi_argv}"
    );
    assert!(
        pi_argv.contains("pi-router-extension.mjs"),
        "pi argv missing extension path: {pi_argv}"
    );
    assert!(
        pi_argv.contains("--multicc-router-script\nrouter-mcp"),
        "pi argv missing router-mcp subcommand: {pi_argv}"
    );
    let ext_path = gateway
        .state
        .join(".multicc")
        .join("runtime")
        .join("pi-router-extension.mjs");
    assert!(
        ext_path.is_file(),
        "pi-router-extension.mjs should be materialized"
    );
    let probe = std::process::Command::new("node")
        .args([
            "--input-type=module",
            "-e",
            "const { createRouterClient } = await import(process.argv[1]);\
             const c = createRouterClient(process.argv[2], 'router-mcp');\
             const listing = await c.initialize();\
             c.close();\
             if (!Array.isArray(listing.tools) || listing.tools.length === 0) process.exit(2);\
             console.log(listing.tools.map(t => t.name).join(','));",
        ])
        .arg(&ext_path)
        .arg(GATEWAY_BIN)
        .output()
        .unwrap();
    assert!(
        probe.status.success(),
        "pi-router-extension.mjs handshake with multicc-gateway router-mcp failed: stdout={} stderr={}",
        String::from_utf8_lossy(&probe.stdout),
        String::from_utf8_lossy(&probe.stderr)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn claude_session_id_already_in_use_auto_retries_with_resume() {
    let gateway = Gateway::start_native();
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"session-in-use-1","text":"session-in-use-test"}"#,
    )
    .await;
    until(&mut socket, "task_shell_routed").await;
    until(&mut socket, "stream_start").await;
    let res = until(&mut socket, "result").await;
    assert_ne!(res["is_error"], Value::Bool(true));
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;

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
    assert_eq!(bound["taskState"]["runState"], "succeeded");
    assert!(bound["taskState"]["apiError"].is_null());
}

#[cfg(unix)]
#[tokio::test]
async fn claude_auto_provider_failover_recovers_in_turn_and_clears_stale_classify_error() {
    let mut gateway = Gateway::start_native();
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["provider"] = Value::from("bad-prov");
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "sticky": true,
            "maxAttempts": 2,
            "candidates": [
                {"providerId": "bad-prov", "cli": "claude", "priority": 1, "enabled": true},
                {"providerId": "good-prov", "cli": "claude", "priority": 2, "enabled": true}
            ]
        });
        bound["taskState"] = serde_json::json!({
            "taskId": "tsk_bound",
            "goal": "同步主分支并验收",
            "phase": "implementing",
            "classifyState": "E",
            "runState": "error",
            "apiError": {
                "category": "invalid_request_model",
                "provider": "claude",
                "rootCause": "stale error"
            }
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "bad-prov",
                "name": "Bad Provider",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/bad",
                        "ANTHROPIC_AUTH_TOKEN": "sk-bad",
                        "ANTHROPIC_MODEL": "bad-model"
                    }
                }
            },
            {
                "id": "good-prov",
                "name": "Good Provider",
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
                    "title": "同步主分支并验收",
                    "runState": "error",
                    "runStateAt": 1700000000000_i64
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
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"failover-1","text":"failover-400-test"}"#,
    )
    .await;

    let mut saw_switched = false;
    let mut saw_good_result = false;
    let mut saw_cleared_task_state = false;
    for _ in 0..40 {
        let raw = match next(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "provider_route_event" && frame["routePhase"] == "switched" {
            assert_eq!(frame["providerId"], "good-prov");
            assert_eq!(frame["attemptNo"], 2);
            saw_switched = true;
        }
        if frame["type"] == "result" && frame["is_error"] != Value::Bool(true) {
            assert_eq!(frame["providerId"], "good-prov");
            saw_good_result = true;
        }
        if frame["type"] == "task_state"
            && frame["classifyState"] == "D"
            && frame["apiError"].is_null()
        {
            saw_cleared_task_state = true;
        }
        if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_switched,
        "expected in-turn provider failover switch event"
    );
    assert!(
        saw_good_result,
        "expected succeeded result on backup provider"
    );
    assert!(
        saw_cleared_task_state,
        "expected task_state broadcast clearing classifyState=E to D and apiError=null"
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
    assert_eq!(bound["taskState"]["classifyState"], "D");
    assert_eq!(bound["taskState"]["runState"], "succeeded");
    assert!(bound["taskState"]["apiError"].is_null());

    let board: Value =
        serde_json::from_str(&fs::read_to_string(gateway.state.join("task_board.json")).unwrap())
            .unwrap();
    assert_eq!(board["tasks"]["tsk_bound"]["runState"], "succeeded");

    let seen_uuids: Vec<String> = fs::read_to_string(gateway.state.join("claude-seen-uuids"))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    assert_eq!(
        seen_uuids.len(),
        2,
        "expected two failover attempts to send distinct user UUIDs, got {seen_uuids:?}"
    );
    assert_ne!(seen_uuids[0], seen_uuids[1]);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_classify_error_and_board_error_reconcile_on_read_without_new_turn() {
    let mut gateway = Gateway::start_native();
    // 1. Complete one real succeeded turn so orchestration.sqlite records authoritative
    //    `classifyState: "D"` with a fresh `classifyStateAt` timestamp.
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"reconcile-seed-1","text":"hello"}"#,
    )
    .await;
    until(&mut socket, "result").await;
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;
    drop(socket);

    // 2. Simulate the exact legacy stale state observed in production:
    //    sessions.json still holds an older `classifyState: "E"` + `apiError`,
    //    and task_board.json still holds `runState: "error"` + `attention.kind: "error"`,
    //    even though orchestration.sqlite already recorded a newer succeeded turn.
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["taskState"] = serde_json::json!({
            "taskId": "tsk_bound",
            "goal": "每小时双机Git同步闭环",
            "phase": "implementing",
            "classifyState": "E",
            "classifyUpdatedAt": 1700000000000_i64,
            "runState": "error",
            "endedAt": 1700000000000_i64,
            "apiError": {
                "category": "network",
                "provider": "claude",
                "rootCause": "stale historical api error",
                "at": 1700000000000_i64
            }
        });
    });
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
                    "title": "每小时双机Git同步闭环",
                    "status": "active",
                    "origin": "session",
                    "runState": "error",
                    "runStateAt": 1700000000000_i64,
                    "attention": {
                        "kind": "error",
                        "at": 1700000000001_i64
                    }
                }
            },
            "modules": {}
        })
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();

    // 3. Without sending any new message, verify WS initial task_state seed reconciles to "D".
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    let seed = until(&mut socket, "task_state").await;
    assert_eq!(seed["classifyState"], "D");
    assert_eq!(seed["goal"], "每小时双机Git同步闭环");
    assert!(seed["apiError"].is_null());

    // 4. Verify Air sync & Air task detail heal stale task_board.json "error" & attention.
    let (sync_status, sync_body) =
        native_shell_request(&gateway, "GET", "/api/air/sync", Value::Null);
    assert_eq!(sync_status, 200, "air sync body: {sync_body}");
    let air_task = sync_body["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "tsk_bound")
        .expect("tsk_bound in /api/air/sync");
    assert_eq!(air_task["runState"], "succeeded");
    assert!(
        air_task["attention"].is_null(),
        "stale error attention should clear: {air_task}"
    );

    let (detail_status, detail_body) =
        native_shell_request(&gateway, "GET", "/api/air/tasks/tsk_bound", Value::Null);
    assert_eq!(detail_status, 200, "air detail body: {detail_body}");
    assert_eq!(detail_body["task"]["runState"], "succeeded");

    // 5. Verify read-only task-shell history endpoint reconciles execution.classify as well.
    let (hist_status, hist_body) = native_shell_request(
        &gateway,
        "GET",
        "/api/task-shell-tasks/tsk_bound/history",
        Value::Null,
    );
    assert_eq!(hist_status, 200, "history body: {hist_body}");
    assert_eq!(hist_body["execution"]["classify"]["classifyState"], "D");
    assert_eq!(hist_body["execution"]["classify"]["state"], "D");
    assert!(hist_body["execution"]["classify"]["apiError"].is_null());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_routing_emits_admission_progress_auto_route_and_persists_between_user_and_assistant()
{
    use axum::{routing::post, Json, Router};

    // Mock Aux HTTP server returning a structured semantic evaluation verdict.
    let aux_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let aux_origin = format!("http://{}", aux_listener.local_addr().unwrap());
    let aux_app = Router::new().route(
        "/v1/messages",
        post(|| async {
            Json(serde_json::json!({
                "content": [{
                    "type": "text",
                    "text": r#"{"tier":"complex","domain":"coding","reason":"涉及并发状态机重构","confidence":0.92}"#
                }]
            }))
        }),
    );
    let aux_server = tokio::spawn(async move {
        let _ = axum::serve(aux_listener, aux_app).await;
    });

    let mut gateway = Gateway::start_native();
    mutate_native_records(&gateway, |sessions| {
        let native = sessions
            .iter_mut()
            .find(|row| row["id"] == "native")
            .unwrap();
        native["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "sticky": true,
            "maxAttempts": 2,
            "routing": {
                "provider": "smart",
                "tiering": "intelligence",
                "evaluator": "aux",
                "preference": "balanced"
            },
            "candidates": [
                {"providerId": "smart-haiku", "cli": "claude", "model": "claude-haiku-4-5", "priority": 1, "enabled": true},
                {"providerId": "smart-opus", "cli": "claude", "model": "claude-opus-4-6", "priority": 2, "enabled": true}
            ]
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "aux-judge",
                "name": "Aux Judge",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": aux_origin,
                        "ANTHROPIC_AUTH_TOKEN": "sk-aux-fixture",
                        "ANTHROPIC_MODEL": "claude-haiku-aux-judge"
                    }
                }
            },
            {
                "id": "smart-haiku",
                "name": "Haiku Line",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/haiku",
                        "ANTHROPIC_AUTH_TOKEN": "sk-haiku",
                        "ANTHROPIC_MODEL": "claude-haiku-4-5"
                    }
                }
            },
            {
                "id": "smart-opus",
                "name": "Opus Line",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/opus",
                        "ANTHROPIC_AUTH_TOKEN": "sk-opus",
                        "ANTHROPIC_MODEL": "claude-opus-4-6"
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
            "providerId": "aux-judge",
            "model": "claude-haiku-aux-judge"
        })
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();

    let mut socket = gateway.connect_with("/ws/chat?session=native", &[]).await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","clientMsgId":"smart-u1","text":"请帮我重构整个并发路由状态机并分析全部边界条件"}"#,
    )
    .await;

    let mut saw_waiting = false;
    let mut auto_route_frame: Option<Value> = None;
    let mut turn_id: Option<String> = None;
    for _ in 0..40 {
        let raw = match next_data(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "message_admission_progress"
            && frame["stage"] == "auto_provider_routing"
            && frame["state"] == "waiting"
        {
            saw_waiting = true;
            if let Some(t) = frame["turnId"].as_str() {
                turn_id = Some(t.to_owned());
            }
        }
        if frame["type"] == "stream_start" {
            if let Some(t) = frame["turnId"].as_str() {
                turn_id = Some(t.to_owned());
            }
        }
        if frame["type"] == "provider_auto_route" {
            auto_route_frame = Some(frame);
        } else if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(
        saw_waiting,
        "expected message_admission_progress(stage=auto_provider_routing, state=waiting)"
    );
    let turn_id = turn_id.expect("expected turnId from waiting/stream_start");
    let expected_note_key = format!("auto-route-{turn_id}-1");
    let live = auto_route_frame.expect("expected live provider_auto_route frame");
    assert_eq!(live["version"], 1);
    assert_eq!(live["mode"], "auto");
    assert_eq!(live["routePhase"], "selected");
    assert_eq!(live["protocol"], "anthropic");
    assert_eq!(live["noteClientMsgId"], expected_note_key);
    assert_eq!(live["model"], "claude-opus-4-6");
    assert_eq!(live["providerId"], "smart-opus");
    assert_eq!(live["tier"], "complex");
    assert_eq!(live["routing"]["source"], "smart");
    assert_eq!(live["routing"]["evaluatorSource"], "aux");
    assert_eq!(live["routing"]["evaluatorModel"], "claude-haiku-aux-judge");
    assert_eq!(live["routing"]["tier"], "complex");
    assert_eq!(live["routing"]["tierLabel"], "复杂");
    assert_eq!(live["routing"]["evalReason"], "涉及并发状态机重构");
    assert_eq!(live["routing"]["cacheLocked"], false);
    drop(socket);

    // Reconnect and verify chat_history persists the auto_route system note between user & assistant.
    let mut socket2 = gateway.connect_with("/ws/chat?session=native", &[]).await;
    let history = until(&mut socket2, "chat_history").await;
    let messages = history["messages"].as_array().expect("history messages");
    let user_idx = messages
        .iter()
        .position(|m| m["role"] == "user" && m["clientMsgId"] == "smart-u1")
        .expect("persisted user row");
    let note_idx = messages
        .iter()
        .position(|m| {
            m["role"] == "system"
                && m["kind"] == "auto_route"
                && m["clientMsgId"] == expected_note_key
        })
        .expect("persisted auto_route system row");
    let assistant_idx = messages
        .iter()
        .position(|m| m["role"] == "assistant")
        .expect("persisted assistant row");
    assert!(
        user_idx < note_idx && note_idx < assistant_idx,
        "expected user < auto_route < assistant, got indices ({user_idx}, {note_idx}, {assistant_idx}): {messages:#?}"
    );
    let note = &messages[note_idx];
    assert_eq!(note["turnId"], turn_id);
    assert!(!note["content"].as_str().unwrap_or("").is_empty());
    assert_eq!(note["autoRoute"]["routePhase"], "selected");
    assert_eq!(note["autoRoute"]["providerId"], "smart-opus");
    assert_eq!(note["autoRoute"]["model"], "claude-opus-4-6");
    assert_eq!(note["autoRoute"]["routing"]["source"], "smart");
    assert_eq!(note["autoRoute"]["routing"]["evaluatorSource"], "aux");
    assert_eq!(
        note["autoRoute"]["routing"]["evaluatorModel"],
        "claude-haiku-aux-judge"
    );
    assert_eq!(
        note["autoRoute"]["routing"]["evalReason"],
        "涉及并发状态机重构"
    );
    assert!(note["autoRoute"].get("type").is_none());
    assert!(note["autoRoute"].get("noteClientMsgId").is_none());

    aux_server.abort();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_routing_failover_emits_and_persists_switched_auto_route() {
    let mut gateway = Gateway::start_native();
    mutate_native_records(&gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            "sticky": true,
            "maxAttempts": 2,
            "routing": {
                "provider": "smart",
                "tiering": "intelligence",
                "evaluator": "local",
                "preference": "balanced"
            },
            "candidates": [
                {"providerId": "bad-prov", "cli": "claude", "priority": 1, "enabled": true},
                {"providerId": "good-prov", "cli": "claude", "priority": 2, "enabled": true}
            ]
        });
    });
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            {
                "id": "bad-prov",
                "name": "Bad Provider",
                "appType": "claude",
                "settingsConfig": {
                    "env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:1/bad",
                        "ANTHROPIC_AUTH_TOKEN": "sk-bad",
                        "ANTHROPIC_MODEL": "bad-model"
                    }
                }
            },
            {
                "id": "good-prov",
                "name": "Good Provider",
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
    gateway.restart_native();

    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"smart-failover-1","text":"failover-400-test"}"#,
    )
    .await;

    let mut saw_waiting = false;
    let mut selected_auto: Option<Value> = None;
    let mut switched_auto: Option<Value> = None;
    let mut turn_id: Option<String> = None;
    for _ in 0..50 {
        let raw = match next_data(&mut socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "message_admission_progress"
            && frame["stage"] == "auto_provider_routing"
            && frame["state"] == "waiting"
        {
            saw_waiting = true;
            if let Some(t) = frame["turnId"].as_str() {
                turn_id = Some(t.to_owned());
            }
        }
        if frame["type"] == "stream_start" {
            if let Some(t) = frame["turnId"].as_str() {
                turn_id = Some(t.to_owned());
            }
        }
        if frame["type"] == "provider_auto_route" {
            if frame["routePhase"] == "selected" {
                selected_auto = Some(frame);
            } else if frame["routePhase"] == "switched" {
                switched_auto = Some(frame);
            }
        } else if frame["type"] == "stream_end" {
            break;
        }
    }
    assert!(saw_waiting, "expected admission progress waiting frame");
    let turn_id = turn_id.expect("expected turnId");
    let selected = selected_auto.expect("expected selected provider_auto_route frame");
    assert_eq!(selected["providerId"], "bad-prov");
    assert_eq!(
        selected["noteClientMsgId"],
        format!("auto-route-{turn_id}-1")
    );
    assert_eq!(selected["routing"]["source"], "smart");
    assert_eq!(selected["routing"]["evaluatorSource"], "local");
    assert!(selected["routing"]["evaluatorModel"].is_null());

    let switched = switched_auto.expect("expected switched provider_auto_route frame");
    let expected_switch_key = format!("auto-route-{turn_id}-2");
    assert_eq!(switched["version"], 1);
    assert_eq!(switched["mode"], "auto");
    assert_eq!(switched["routePhase"], "switched");
    assert_eq!(switched["providerId"], "good-prov");
    assert_eq!(switched["model"], "good-model");
    assert_eq!(switched["noteClientMsgId"], expected_switch_key);
    assert_eq!(switched["routing"]["source"], "smart_switch");
    assert_eq!(switched["routing"]["evaluatorSource"], "failover");
    assert_eq!(switched["routing"]["prevProviderName"], "Bad Provider");
    assert!(!switched["routing"]["reasonCode"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    until(&mut socket, "session_queue").await;
    drop(socket);

    // Reconnect and verify both selected and switched auto_route rows are persisted before assistant.
    let mut socket2 = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    let history = until(&mut socket2, "chat_history").await;
    let messages = history["messages"].as_array().expect("history messages");
    let user_idx = messages
        .iter()
        .position(|m| m["role"] == "user" && m["content"] == "failover-400-test")
        .expect("persisted user row");
    let selected_idx = messages
        .iter()
        .position(|m| {
            m["role"] == "system"
                && m["kind"] == "auto_route"
                && m["clientMsgId"] == format!("auto-route-{turn_id}-1")
        })
        .expect("persisted selected auto_route row");
    let switched_idx = messages
        .iter()
        .position(|m| {
            m["role"] == "system"
                && m["kind"] == "auto_route"
                && m["clientMsgId"] == expected_switch_key
        })
        .expect("persisted switched auto_route row");
    let assistant_idx = messages
        .iter()
        .position(|m| m["role"] == "assistant")
        .expect("persisted assistant row");
    assert!(
        user_idx < selected_idx && selected_idx < switched_idx && switched_idx < assistant_idx,
        "expected user < selected < switched < assistant, got ({user_idx}, {selected_idx}, {switched_idx}, {assistant_idx}): {messages:#?}"
    );
    let sw_row = &messages[switched_idx];
    assert_eq!(sw_row["autoRoute"]["routePhase"], "switched");
    assert_eq!(sw_row["autoRoute"]["providerId"], "good-prov");
    assert_eq!(sw_row["autoRoute"]["routing"]["source"], "smart_switch");
    assert_eq!(
        sw_row["autoRoute"]["routing"]["evaluatorSource"],
        "failover"
    );
    assert_eq!(
        sw_row["autoRoute"]["routing"]["prevProviderName"],
        "Bad Provider"
    );
}

/// Bound session with a non-sticky smart pool: `bad-prov` runs `bad-model`, which
/// the fixture CLI rejects for `failover-400-test`; `good-prov` answers. Every
/// turn fails for the text `fail`.
#[cfg(unix)]
fn smart_bad_good_pool(gateway: &mut Gateway) {
    mutate_native_records(gateway, |sessions| {
        let bound = sessions
            .iter_mut()
            .find(|row| row["id"] == "bound")
            .unwrap();
        bound["providerSelection"] = serde_json::json!({
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
            // Not sticky: a pick on the next turn comes from the pool, not the last line.
            "sticky": false,
            "maxAttempts": 2,
            "routing": {
                "provider": "smart",
                "tiering": "intelligence",
                "evaluator": "local",
                "preference": "balanced"
            },
            "candidates": [
                {"providerId": "bad-prov", "cli": "claude", "priority": 1, "enabled": true},
                {"providerId": "good-prov", "cli": "claude", "priority": 2, "enabled": true}
            ]
        });
    });
    let line = |id: &str, name: &str, model: &str| {
        serde_json::json!({
            "id": id,
            "name": name,
            "appType": "claude",
            "settingsConfig": {"env": {
                "ANTHROPIC_BASE_URL": format!("http://127.0.0.1:1/{id}"),
                "ANTHROPIC_AUTH_TOKEN": format!("sk-{id}"),
                "ANTHROPIC_MODEL": model
            }}
        })
    };
    fs::write(
        gateway.state.join("providers.json"),
        serde_json::json!([
            line("bad-prov", "Bad Provider", "bad-model"),
            line("good-prov", "Good Provider", "good-model")
        ])
        .to_string(),
    )
    .unwrap();
    gateway.restart_native();
}

/// Sends one task-shell message and returns the `provider_auto_route` frames of
/// that turn, in order, once the turn has settled.
#[cfg(unix)]
async fn smart_turn(socket: &mut Ws, client_msg_id: &str, text_body: &str) -> Vec<Value> {
    send_text(
        socket,
        &serde_json::json!({
            "type": "user_message",
            "taskShell": true,
            "clientMsgId": client_msg_id,
            "text": text_body
        })
        .to_string(),
    )
    .await;
    let mut routes = Vec::new();
    for _ in 0..80 {
        let raw = match next_data(socket).await {
            Message::Text(text) => text,
            _ => continue,
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "provider_auto_route" {
            routes.push(frame);
        } else if frame["type"] == "stream_end" {
            break;
        }
    }
    until(socket, "session_queue").await;
    routes
}

#[cfg(unix)]
fn bound_last_route(gateway: &Gateway) -> Value {
    let file = gateway.state.join("sessions.json");
    let data = multicc_core::js::to_serde(
        &multicc_core::durable_state::load_or_recover(&file)
            .unwrap()
            .unwrap(),
    );
    data.as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "bound")
        .unwrap()["autoProviderLastRoute"]
        .clone()
}

/// Across turns, end to end through the fixture CLI: the line that failed in one
/// turn is not tried again first in the next, and the finished turn is recorded
/// as `lastTurn` for the next judgement.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn smart_routing_next_turn_starts_off_the_line_that_failed_and_records_the_last_turn() {
    let mut gateway = Gateway::start_native();
    smart_bad_good_pool(&mut gateway);
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;

    // Turn 1: bad-prov first (priority), fails, switches to good-prov.
    let first = smart_turn(&mut socket, "cross-turn-1", "failover-400-test").await;
    let phases: Vec<(&str, &str)> = first
        .iter()
        .map(|f| {
            (
                f["routePhase"].as_str().unwrap_or(""),
                f["providerId"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        phases,
        [("selected", "bad-prov"), ("switched", "good-prov")],
        "{first:#?}"
    );
    let last = bound_last_route(&gateway);
    assert_eq!(last["lastTurn"]["providerId"], "good-prov", "{last:#}");
    assert_eq!(last["lastTurn"]["model"], "good-model");
    assert_eq!(last["lastTurn"]["outcome"], "succeeded");

    // Turn 2: route health remembers bad-prov, so the turn starts on good-prov
    // and never needs a switch.
    let second = smart_turn(&mut socket, "cross-turn-2", "failover-400-test").await;
    assert_eq!(second.len(), 1, "no switch expected: {second:#?}");
    assert_eq!(second[0]["routePhase"], "selected");
    assert_eq!(second[0]["providerId"], "good-prov");
    let skipped = second[0]["routing"]["trace"]["response"]["skipped"].to_string();
    assert!(
        skipped.contains("bad-prov"),
        "bad-prov must be skipped: {skipped}"
    );

    // Turn 3: every line fails. The failure is recorded with its error, and the
    // failed line is not made sticky.
    let third = smart_turn(&mut socket, "cross-turn-3", "fail").await;
    assert!(!third.is_empty());
    let last = bound_last_route(&gateway);
    assert!(last["providerId"].is_null(), "{last:#}");
    assert_eq!(last["lastTurn"]["outcome"], "failed", "{last:#}");
    assert!(last["lastTurn"]["providerId"].is_string());
    assert!(
        last["lastTurn"]["error"]["category"].is_string(),
        "error recorded: {last:#}"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_task_shell_cancel_is_idempotent_on_duplicate_and_ended_turns_but_fences_newer_turns(
) {
    let gateway = Gateway::start_native();
    let path = "/ws/chat?session=bound&shell=shell-bound";
    let mut socket = gateway.connect_with(path, &[]).await;
    let init = until(&mut socket, "system").await;
    assert_eq!(init["is_streaming"], false);
    assert!(init["activeTurnId"].is_null(), "{init}");
    until(&mut socket, "session_queue").await;

    // 1) Start Turn 1 ("hold") and verify reconnect init carries activeTurnId.
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cancel-hold-1","text":"hold"}"#,
    )
    .await;
    until(&mut socket, "task_shell_routed").await;
    let turn1 = until(&mut socket, "stream_start").await["turnId"].clone();
    until(&mut socket, "stream_event").await;

    drop(socket);
    let mut socket = gateway.connect_with(path, &[]).await;
    let live_init = until(&mut socket, "system").await;
    assert_eq!(live_init["is_streaming"], true);
    assert_eq!(live_init["activeTurnId"], turn1);
    until(&mut socket, "session_queue").await;

    // 2) Cancel with wrong turnId while Turn 1 is live -> must reject with stale_control.
    send_text(
        &mut socket,
        r#"{"type":"cancel","taskShell":true,"clientMsgId":"cancel-wrong","turnId":"wrong-turn"}"#,
    )
    .await;
    let wrong_err = loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            panic!("expected stale_control error");
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "error" {
            break frame;
        }
    };
    assert_eq!(wrong_err["code"], "stale_control");
    assert_eq!(wrong_err["clientMsgId"], "cancel-wrong");

    // 3) Duplicate rapid cancels for the same live Turn 1 must both settle idempotently
    //    without returning stale_control ("The task has moved to another turn").
    send_text(
        &mut socket,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-t1-a","turnId":turn1})
            .to_string(),
    )
    .await;
    send_text(
        &mut socket,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-t1-b","turnId":turn1})
            .to_string(),
    )
    .await;
    let mut routed_ids = Vec::new();
    let mut saw_stream_end = false;
    while routed_ids.len() < 2 || !saw_stream_end {
        let Message::Text(raw) = next_data(&mut socket).await else {
            panic!("expected text frame during duplicate cancel");
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        match frame["type"].as_str() {
            Some("task_shell_routed") => {
                assert_eq!(frame["decision"], "cancel", "{frame}");
                routed_ids.push(frame["clientMsgId"].as_str().unwrap().to_owned());
            }
            Some("stream_end") => saw_stream_end = true,
            Some("error") => panic!("duplicate cancel must not fail: {frame}"),
            _ => {}
        }
    }
    assert!(routed_ids.contains(&"cancel-t1-a".to_owned()));
    assert!(routed_ids.contains(&"cancel-t1-b".to_owned()));

    // 4) Session is now idle (Turn 1 already ended). Another cancel for Turn 1
    //    must settle idempotently and return a stream_end sync frame rather than
    //    emitting stale_control ("The task has moved to another turn").
    send_text(
        &mut socket,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-t1-ended","turnId":turn1})
            .to_string(),
    )
    .await;
    let mut saw_ended_route = false;
    let mut saw_ended_sync = false;
    while !saw_ended_route || !saw_ended_sync {
        let Message::Text(raw) = next_data(&mut socket).await else {
            panic!("expected text frame during ended-turn cancel");
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        match frame["type"].as_str() {
            Some("task_shell_routed") if frame["clientMsgId"] == "cancel-t1-ended" => {
                assert_eq!(frame["decision"], "cancel");
                saw_ended_route = true;
            }
            Some("stream_end") if frame["turnId"] == turn1 => {
                saw_ended_sync = true;
            }
            Some("error") => panic!("already-ended cancel must not return error: {frame}"),
            _ => {}
        }
    }

    // 5) Start Turn 2 ("hold"): a stale cancel naming Turn 1 MUST still be fenced
    //    with stale_control so Turn 2 is never killed by an obsolete turn id.
    send_text(
        &mut socket,
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cancel-hold-2","text":"hold"}"#,
    )
    .await;
    until(&mut socket, "task_shell_routed").await;
    let turn2 = until(&mut socket, "stream_start").await["turnId"].clone();
    assert_ne!(turn2, turn1);
    until(&mut socket, "stream_event").await;

    send_text(
        &mut socket,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-stale-t1","turnId":turn1})
            .to_string(),
    )
    .await;
    let stale_err = loop {
        let Message::Text(raw) = next_data(&mut socket).await else {
            panic!("expected stale_control error for Turn 1 while Turn 2 is active");
        };
        let frame: Value = serde_json::from_str(&raw).unwrap();
        if frame["type"] == "error" {
            break frame;
        }
    };
    assert_eq!(stale_err["code"], "stale_control");
    assert_eq!(stale_err["clientMsgId"], "cancel-stale-t1");

    // Clean up Turn 2 using its real turnId.
    send_text(
        &mut socket,
        &serde_json::json!({"type":"cancel","taskShell":true,"clientMsgId":"cancel-t2-ok","turnId":turn2})
            .to_string(),
    )
    .await;
    assert_eq!(
        until(&mut socket, "task_shell_routed").await["decision"],
        "cancel"
    );
    until(&mut socket, "stream_end").await;
}
