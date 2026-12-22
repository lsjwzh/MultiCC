//! Chat WebSocket integration through the standalone Rust gateway and local CLI fixtures.
#![cfg(unix)]

mod common;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::net::TcpStream as TokioTcp;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, error::Error as WsError, Message},
    MaybeTlsStream, WebSocketStream,
};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");

type Ws = WebSocketStream<MaybeTlsStream<TokioTcp>>;

struct Gateway {
    dir: PathBuf,
    state: PathBuf,
    port: u16,
    child: Child,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child_with_timeout(&mut self.child, Duration::from_secs(8));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Gateway {
    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    /// Upgrades a socket through the public Rust gateway.
    async fn connect_with(&self, path: &str, headers: &[(&str, &str)]) -> Ws {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut request = format!("ws://127.0.0.1:{}{path}", self.port)
                .into_client_request()
                .unwrap();
            for (name, value) in headers {
                request.headers_mut().append(
                    tokio_tungstenite::tungstenite::http::HeaderName::from_bytes(name.as_bytes())
                        .unwrap(),
                    value.parse().unwrap(),
                );
            }
            match connect_async(request).await {
                Ok((socket, _)) => return socket,
                Err(WsError::Http(response)) if response.status() == 503 => {
                    assert!(
                        Instant::now() < deadline,
                        "still 503 after 15 s\n{}",
                        self.log()
                    );
                    tokio::time::sleep(Duration::from_millis(30)).await;
                }
                Err(error) => panic!("upgrade failed: {error}\n{}", self.log()),
            }
        }
    }

    /// Sends raw bytes and returns everything the front door wrote back.
    fn raw(&self, request: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = stream.read_to_end(&mut out);
        String::from_utf8_lossy(&out).into_owned()
    }
}

async fn next(ws: &mut Ws) -> Message {
    tokio::time::timeout(Duration::from_secs(20), ws.next())
        .await
        .expect("timed out waiting for a frame")
        .expect("stream ended")
        .expect("frame error")
}

/// Reads until the next data frame, skipping the pings the front door sends.
async fn next_data(ws: &mut Ws) -> Message {
    loop {
        match next(ws).await {
            Message::Ping(_) | Message::Pong(_) => continue,
            other => return other,
        }
    }
}

async fn text(ws: &mut Ws, expected: &str) {
    match next_data(ws).await {
        Message::Text(got) => assert_eq!(got.as_str(), expected),
        other => panic!("expected text {expected:?}, got {other:?}"),
    }
}

async fn send_text(ws: &mut Ws, value: &str) {
    ws.send(Message::Text(value.to_string().into()))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn late_heartbeat_tick_leaves_time_for_a_pong() {
    use futures_util::FutureExt;
    use multicc_core::workspace_sockets::{Heartbeat, HeartbeatTick};
    let mut timer = multicc_gateway::ws_chat::heartbeat_interval();
    let mut heartbeat = Heartbeat::default();
    let period = Duration::from_secs(30);
    for _ in 0..3 {
        timer.tick().await;
        assert_eq!(
            heartbeat.tick_at(tokio::time::Instant::now().into_std()),
            HeartbeatTick::Ping
        );
    }
    tokio::time::advance(4 * period).await;
    timer.tick().await;
    assert_eq!(
        heartbeat.tick_at(tokio::time::Instant::now().into_std()),
        HeartbeatTick::Ping
    );
    assert!(timer.tick().now_or_never().is_none());
    let mut unresponsive = heartbeat.clone();
    heartbeat.on_pong();
    timer.tick().await;
    let now = tokio::time::Instant::now().into_std();
    assert_eq!(unresponsive.tick_at(now), HeartbeatTick::Terminate);
    assert_eq!(heartbeat.tick_at(now), HeartbeatTick::Ping);
    assert_eq!(heartbeat.missed_pongs(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_handshake_is_answered_with_the_planners_status_and_body() {
    use multicc_gateway::ws_handshake::{plan, Request};
    let gateway = Gateway::start_native();
    // (upgrade, key, version)
    let cases: [(Option<&str>, Option<&str>, Option<&str>); 4] = [
        (Some("websocket"), None, Some("13")),
        (
            Some("websocket"),
            Some("dGhlIHNhbXBsZSBub25jZQ=="),
            Some("7"),
        ),
        (Some("websocket"), Some("dGhlIHNhbXBsZSBub25jZQ=="), None),
        (Some("websocket"), Some("not base64 at all!!"), Some("13")),
    ];
    for (upgrade, key, version) in cases {
        let mut request =
            String::from("GET /ws/chat HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\n");
        if let Some(value) = upgrade {
            request.push_str(&format!("Upgrade: {value}\r\n"));
        }
        if let Some(value) = key {
            request.push_str(&format!("Sec-WebSocket-Key: {value}\r\n"));
        }
        if let Some(value) = version {
            request.push_str(&format!("Sec-WebSocket-Version: {value}\r\n"));
        }
        request.push_str("\r\n");
        let planned = plan(&Request {
            method: "GET",
            upgrade,
            key,
            version,
            protocol: None,
        });
        assert!(!planned.accepted, "case must be a refusal: {request:?}");
        let planned = String::from_utf8(planned.response).unwrap();
        let (planned_head, planned_body) = planned.split_once("\r\n\r\n").unwrap();
        let wire = gateway.raw(&request);
        let (head, body) = wire
            .split_once("\r\n\r\n")
            .unwrap_or_else(|| panic!("no response for {request:?}: {wire:?}"));
        assert_eq!(
            head.lines().next().unwrap(),
            planned_head.lines().next().unwrap(),
            "status line for {request:?}"
        );
        assert_eq!(body, planned_body, "body for {request:?}");
        let lowered = head.to_ascii_lowercase();
        for line in planned_head.lines().skip(1) {
            assert!(
                lowered.contains(&line.to_ascii_lowercase()),
                "header {line:?} missing from {head:?}"
            );
        }
    }
}

#[cfg(unix)]
const NATIVE_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' "$$" >> "$HOME/claude-pids"
resume=no
turns=0
configuration=
read_configuration=no
for arg in "$@"; do
    if [ "$read_configuration" = yes ]; then
        configuration=$arg
        read_configuration=no
    fi
    case "$arg" in
        --resume=*) resume=yes ;;
        --mcp-config) read_configuration=yes ;;
    esac
done
ask_user() {
    url=$(printf '%s\n' "$configuration" | /usr/bin/sed -n 's/.*"url":"\([^"]*\)".*/\1/p')
    auth=$(printf '%s\n' "$configuration" | /usr/bin/sed -n 's/.*"Authorization":"\([^"]*\)".*/\1/p')
    /usr/bin/curl --noproxy '*' --silent --show-error --max-time 5 \
        -H "Authorization: $auth" -H 'Content-Type: application/json' \
        -d '{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"wait_for_user_answer","arguments":{"question":"Which workspace?","options":["local","remote"]}}}' "$url"
}
while IFS= read -r line; do
    case "$line" in
        *'"type":"user"'*)
            msg_uuid=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"uuid":"\([^"]*\)".*/\1/p')
            if [ -n "$msg_uuid" ]; then
                seen_dup=no
                if [ -f "$HOME/claude-seen-uuids" ]; then
                    while IFS= read -r seen_u; do
                        if [ "$seen_u" = "$msg_uuid" ]; then
                            seen_dup=yes
                            break
                        fi
                    done < "$HOME/claude-seen-uuids"
                fi
                if [ "$seen_dup" = yes ]; then
                    printf '{"type":"command_lifecycle","command_uuid":"%s","state":"completed"}\n' "$msg_uuid"
                    continue
                fi
                printf '%s\n' "$msg_uuid" >> "$HOME/claude-seen-uuids"
            fi
            ;;
    esac
    case "$line" in
        *'"subtype":"initialize"'*|*'"subtype":"interrupt"'*)
            case "$line" in *'"subtype":"interrupt"'*) printf 'cancelled\n' >> "$HOME/interrupted" ;; esac
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"subtype":"mcp_set_servers"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"added":[],"removed":[],"errors":{}}}}\n' "$id"
            ;;
        *'"type":"user"'*'"text":"hold"'*)
            printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"等待取消"}}}'
            ;;
        *'"type":"user"'*'"text":"ask"'*)
            response=$(ask_user)
            case "$response" in
                *'waiting_reply_signal_recorded'*)
                    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"Which workspace?","usage":{}}' ;;
                *)
                    printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["question tool failed"]}' ;;
            esac
            ;;
        *'"type":"user"'*'"text":"fail"'*)
            printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["fixture upstream timeout"]}'
            ;;
        *'"type":"user"'*'"text":"session-in-use-test"'*)
            if [ "$resume" = no ]; then
                printf 'Error: Session ID 14416f6b-517b-462a-9014-de7a117be276 is already in use.\n' >&2
                exit 1
            fi
            printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"恢复成功"}]}}'
            printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"恢复成功","usage":{"input_tokens":1}}'
            ;;
        *'"type":"user"'*'"text":"failover-400-test"'*)
            if [ "$ANTHROPIC_MODEL" = "bad-model" ]; then
                printf '%s\n' '{"type":"assistant","is_api_error_message":true,"error":"invalid_request_error","message":{"model":"<synthetic>","content":[{"type":"text","text":"API Error: 400 [1211][模型不存在，请检查模型代码。][req-test]"}]}}'
                printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["API Error: 400 [1211][模型不存在，请检查模型代码。][req-test]"]}'
            else
                printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"备用线路成功"}]}}'
                printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"备用线路成功","usage":{"input_tokens":1}}'
            fi
            ;;
        *'"type":"user"'*'"text":"background-resident"'*)
            printf '%s\n' '{"type":"system","subtype":"task_started","task_id":"probe"}'
            printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"调查开始"}]}}'
            printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"调查开始","usage":{"input_tokens":1}}'
            ( /bin/sleep 1
              printf '%s\n' '{"type":"system","subtype":"task_notification","task_id":"probe","status":"completed"}'
              printf '%s\n' '{"type":"user","message":{"content":"background complete"}}'
              printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"调查完成"}]}}'
              printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"origin":{"kind":"task-notification"},"result":"调查完成","usage":{"input_tokens":2}}'
            ) &
            ;;
        *'"type":"user"'*'"text":"provider-test"'*)
            case "$ANTHROPIC_AUTH_TOKEN:$ANTHROPIC_API_KEY" in
                proxy-route_*:)
                    response=$(/usr/bin/curl --noproxy '*' --silent --show-error --max-time 5 \
                        -H "Authorization: Bearer $ANTHROPIC_AUTH_TOKEN" \
                        -H 'Content-Type: application/json' \
                        -d '{"model":"sonnet","messages":[]}' "$ANTHROPIC_BASE_URL/v1/messages") ;;
                *) response='invalid child credentials' ;;
            esac
            case "$response" in
                '{"echo":"[REDACTED_PROVIDER_ROUTE]","text":"中文"}')
                    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"自定义线路","usage":{}}' ;;
                *) printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["provider fixture response did not match"]}' ;;
            esac
            ;;
        *'"type":"user"'*'classify-long-reply'*)
            turns=$((turns + 1))
            printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"已查明会话状态判定缺失根因并准备好恢复纯 Rust 分类器，是否需要我立即开始实现？"}]}}'
            printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0,"usage":{}}'
            ;;
        *'"type":"user"'*)
            turns=$((turns + 1))
            if [ "$resume" = yes ] || [ "$turns" -gt 1 ]; then reply='沿用上下文'; else reply='首次回复'; fi
            printf '{"type":"assistant","message":{"content":[{"type":"text","text":"%s"}]}}\n' "$reply"
            printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0,"usage":{}}'
            ;;
    esac
done
"#;

#[cfg(unix)]
impl Gateway {
    fn start_native() -> Self {
        Self::start_native_with_path("")
    }

    fn start_native_with_path(path: &str) -> Self {
        use std::os::unix::fs::PermissionsExt;
        let nonce = multicc_core::random_id::random_uuid_v4().unwrap();
        let dir = std::env::temp_dir().join(format!(
            "multicc-ws-chat-native-{}-{nonce}",
            std::process::id()
        ));
        let state = dir.join("state");
        let work = dir.join("work");
        let shell_work = dir.join("shell-work");
        let binary = dir.join("claude-fixture");
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&shell_work).unwrap();
        let shell_work = shell_work.canonicalize().unwrap();
        fs::write(&binary, NATIVE_CLAUDE).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            state.join("sessions.json"),
            serde_json::json!([{
                "id":"native", "kind":"chat", "type":"gateway", "cwd":work, "cli":"claude",
            }, {
                "id":"internal", "kind":"chat", "taskExecutionSlot":true, "cli":"claude",
            }, {
                "id":"bound", "kind":"chat", "cli":"claude", "dirId":"fixture-dir", "taskBoundTaskId":"tsk_bound",
                "worktreePath":shell_work, "branch":"multicc/bound", "workspaceState":"awake"
            }])
            .to_string(),
        )
        .unwrap();
        let ledger = state.join("task-shells.sqlite");
        let mut tasks =
            multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
        for (kind, id, row) in [
            (
                "shell",
                "shell-bound",
                serde_json::json!({"id":"shell-bound","sourceSessionId":"bound",
             "dirId":"fixture-dir","currentTaskId":"tsk_bound","defaultTaskId":"tsk_bound","standalone":true,"cursorVersion":0}),
            ),
            (
                "task",
                "tsk_bound",
                serde_json::json!({"id":"tsk_bound","sessionId":"bound","ownerShellId":"shell-bound",
             "dirId":"fixture-dir","title":"bound task","ready":true,"taskFirst":true}),
            ),
            (
                "link",
                "shell-bound:tsk_bound",
                serde_json::json!({"shellId":"shell-bound","taskId":"tsk_bound"}),
            ),
            (
                "workspace:record",
                "ws_bound",
                serde_json::json!({"id":"ws_bound","dirId":"fixture-dir",
             "path":shell_work,"branch":"multicc/bound","residency":"resident"}),
            ),
            (
                "workspace:binding",
                "bound",
                serde_json::json!({"sessionId":"bound","workspaceId":"ws_bound"}),
            ),
        ] {
            tasks
                .run(
                    &serde_json::json!({"op":"set","kind":kind,"id":id,"body":row.to_string()})
                        .to_string(),
                )
                .unwrap();
        }
        drop(tasks);
        Self::launch_native(dir, state, path)
    }

    fn stop_native(&mut self) {
        common::kill_gateway_process_group(&mut self.child);
    }

    fn restart_native(&mut self) {
        self.restart_native_with_path("");
    }

    fn restart_native_with_path(&mut self, path: &str) {
        self.restart_native_with_env(path, &[]);
    }

    fn restart_native_with_env(&mut self, path: &str, extra_env: &[(&str, &str)]) {
        self.stop_native();
        let mut next =
            Self::launch_native_with_env(self.dir.clone(), self.state.clone(), path, extra_env);
        std::mem::swap(self, &mut next);
        // Drop the old process handle without removing the reused state.
        next.dir = PathBuf::new();
    }

    fn launch_native(dir: PathBuf, state: PathBuf, path: &str) -> Self {
        Self::launch_native_with_env(dir, state, path, &[])
    }

    fn launch_native_with_env(
        dir: PathBuf,
        state: PathBuf,
        path: &str,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let binary = dir.join("claude-fixture");
        let log = fs::File::create(dir.join("gateway.log")).unwrap();
        let executable =
            std::env::var_os("MULTICC_WS_CHAT_PROOF_GATEWAY").unwrap_or_else(|| GATEWAY_BIN.into());
        let mut command = Command::new(executable);
        command
            .arg("serve")
            .arg("--cwd")
            .arg(&dir)
            .arg("--no-node")
            .arg("--ephemeral-loopback")
            .env_clear()
            .env("ACCESS_TOKEN", "gateway-chat-fixture-token")
            .env("PATH", path)
            .env("HOME", &state)
            .env("MULTICC_DATA_DIR", &state)
            .env("MULTICC_CLAUDE_BIN", &binary)
            .env("CODEX_BIN", dir.join("codex-fixture"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for (k, v) in extra_env {
            command.env(k, v);
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("start production gateway");
        let mut gateway = Gateway {
            dir,
            state,
            port: 0,
            child,
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let log = gateway.log();
            if let Some(port) = log.lines().find_map(|line| {
                line.split("listening on 127.0.0.1:")
                    .nth(1)?
                    .split_whitespace()
                    .next()?
                    .parse()
                    .ok()
            }) {
                gateway.port = port;
                break;
            }
            assert!(
                gateway.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{log}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        // `listening on` is logged right after bind, before `--no-node` runs
        // startup initializers (`ensure_aux`, `adopt_first_tasks`, queue
        // recovery) that write `sessions.json`. Wait for `/readyz` so the
        // accept loop is live and startup writes have settled before tests
        // mutate `sessions.json`.
        loop {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", gateway.port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if stream
                    .write_all(
                        b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                    )
                    .is_ok()
                {
                    let mut reply = Vec::new();
                    let _ = stream.read_to_end(&mut reply);
                    if reply.starts_with(b"HTTP/1.1 200") {
                        break;
                    }
                }
            }
            assert!(
                gateway.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                "{}",
                gateway.log()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        gateway
    }

    fn assert_native_process_tree(&self) {
        let output = Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,ppid=,comm="])
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = String::from_utf8_lossy(&output.stdout);
        let rows: Vec<_> = output
            .lines()
            .filter_map(|line| {
                let mut fields = line.split_whitespace();
                Some((
                    fields.next()?.parse::<u32>().ok()?,
                    fields.next()?.parse::<u32>().ok()?,
                    fields.next()?,
                ))
            })
            .collect();
        let mut tree = vec![self.child.id()];
        let mut cursor = 0;
        while let Some(pid) = tree.get(cursor).copied() {
            tree.extend(
                rows.iter()
                    .filter(|(_, parent, _)| *parent == pid)
                    .map(|(child, _, _)| *child),
            );
            cursor += 1;
        }
        assert!(tree.len() >= 2, "provider process was not running");
        println!(
            "隔离监听 127.0.0.1:{}，网关 PID {}",
            self.port,
            self.child.id()
        );
        println!("ps -A -o pid=,ppid=,comm=（网关及其后代）");
        let mut node_count = 0;
        for (pid, parent, command) in rows.into_iter().filter(|row| tree.contains(&row.0)) {
            println!("{pid} {parent} {command}");
            if matches!(
                Path::new(command).file_name().unwrap_or_default().to_str(),
                Some("node" | "nodejs" | "node.exe")
            ) {
                node_count += 1;
            }
        }
        println!("进程树内 Node 进程数 {node_count}");
        assert_eq!(node_count, 0);
    }
}

#[cfg(unix)]
fn native_shell_request(gateway: &Gateway, method: &str, path: &str, body: Value) -> (u16, Value) {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let reply = gateway.raw(&format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer gateway-chat-fixture-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    ));
    let (head, body) = reply.split_once("\r\n\r\n").expect("HTTP response");
    let status = head
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, serde_json::from_str(body).expect(&reply))
}

#[cfg(unix)]
fn shell_fixture_row(gateway: &Gateway, kind: &str, id: &str, row: Value) {
    let ledger = gateway.state.join("task-shells.sqlite");
    let mut store = multicc_core::task_store::TaskStore::open(ledger.to_str().unwrap()).unwrap();
    store
        .run(
            &serde_json::json!({"op":"set","kind":kind,"id":id,"body":row.to_string()}).to_string(),
        )
        .unwrap();
}

#[cfg(unix)]
fn mutate_native_records(gateway: &Gateway, apply: impl FnOnce(&mut Vec<Value>)) {
    use multicc_core::{durable_state, js};
    let file = gateway.state.join("sessions.json");
    let mut data = durable_state::load_or_recover(&file)
        .unwrap()
        .map(|v| js::to_serde(&v))
        .unwrap_or_else(|| Value::Array(Vec::new()));
    apply(data.as_array_mut().expect("sessions.json array"));
    durable_state::save(&file, "sessions", &js::from_serde(&data)).unwrap();
}

#[cfg(unix)]
fn add_native_record(gateway: &Gateway, record: Value) {
    mutate_native_records(gateway, |records| records.push(record));
}

#[cfg(unix)]
#[tokio::test]
async fn native_shell_registration_is_idempotent_and_rolls_back_an_identity_conflict() {
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    add_native_record(
        &gateway,
        serde_json::json!({"id":"empty","kind":"chat","dirId":"fixture-dir","cli":"claude","label":"Empty"}),
    );
    add_native_record(
        &gateway,
        serde_json::json!({"id":"conflict","kind":"chat","dirId":"fixture-dir","cli":"claude","taskBoundTaskId":"tsk_bound"}),
    );
    gateway.restart_native();
    let post = |id: &str| {
        native_shell_request(
            &gateway,
            "POST",
            "/api/task-shells",
            serde_json::json!({"sessionId":id}),
        )
    };
    let (status, first) = post("empty");
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["currentTaskId"], first["defaultTaskId"]);
    assert_eq!(first["tasks"][0]["sessionId"], "empty");
    assert_eq!(first["receipts"], serde_json::json!([]));
    assert_eq!(post("empty"), (200, first.clone()));
    let path = format!("/api/task-shells/{}", first["id"].as_str().unwrap());
    assert_eq!(
        native_shell_request(&gateway, "GET", &path, Value::Null),
        (200, first)
    );

    let (status, rejected) = post("conflict");
    assert_eq!(status, 409, "{rejected}");
    assert_eq!(rejected["code"], "task_identity_mismatch");
    let id = multicc_core::task_shell::chat::source_shell_id("conflict");
    let (status, absent) = native_shell_request(
        &gateway,
        "GET",
        &format!("/api/task-shells/{id}"),
        Value::Null,
    );
    assert_eq!(status, 404, "{absent}");
    assert_eq!(absent["code"], "shell_not_found");
}

#[cfg(unix)]
#[tokio::test]
async fn native_shell_routes_from_another_session_and_replays_the_target_receipt() {
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    let work = gateway.dir.join("other-worktree");
    fs::create_dir(&work).unwrap();
    let work = work.canonicalize().unwrap();
    add_native_record(
        &gateway,
        serde_json::json!({"id":"other","kind":"chat","dirId":"fixture-dir","cli":"claude",
        "taskBoundTaskId":"tsk_other","workspaceState":"awake","worktreePath":work,"branch":"multicc/other"}),
    );
    for (kind, id, row) in [
        (
            "shell",
            "shell-bound",
            serde_json::json!({"id":"shell-bound","sourceSessionId":"bound","dirId":"fixture-dir",
            "currentTaskId":"tsk_other","defaultTaskId":"tsk_other","standalone":false,"cursorVersion":1}),
        ),
        (
            "task",
            "tsk_other",
            serde_json::json!({"id":"tsk_other","sessionId":"other","ownerShellId":"shell-bound",
            "ready":true,"taskFirst":true,"dirId":"fixture-dir","title":"Other"}),
        ),
        (
            "link",
            "shell-bound:tsk_other",
            serde_json::json!({"shellId":"shell-bound","taskId":"tsk_other"}),
        ),
        (
            "workspace:record",
            "ws_other",
            serde_json::json!({"id":"ws_other","dirId":"fixture-dir","path":work,
            "branch":"multicc/other","residency":"resident"}),
        ),
        (
            "workspace:binding",
            "other",
            serde_json::json!({"sessionId":"other","workspaceId":"ws_other"}),
        ),
    ] {
        shell_fixture_row(&gateway, kind, id, row);
    }
    gateway.restart_native();
    let select = |task, version| {
        native_shell_request(
            &gateway,
            "POST",
            "/api/task-shells/shell-bound/select-target",
            serde_json::json!({"taskId":task,"expectedCursorVersion":version}),
        )
    };
    let (status, stale) = select("tsk_bound", 0);
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["code"], "stale_shell_cursor");
    assert_eq!(select("tsk_other", 1).1["changed"], false);
    let mut source = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    let mut target = gateway
        .connect_with("/ws/chat?session=other&shell=shell-bound", &[])
        .await;
    until(&mut source, "session_queue").await;
    until(&mut target, "session_queue").await;
    let send =
        r#"{"type":"user_message","taskShell":true,"clientMsgId":"cross-1","text":"across"}"#;
    send_text(&mut source, send).await;
    let receipt = until(&mut source, "task_shell_routed").await;
    assert_eq!(receipt["taskId"], "tsk_other");
    assert_eq!(receipt["sessionId"], "other");
    assert_eq!(
        until(&mut target, "chat_msg_meta").await["message"]["content"],
        "across"
    );
    until(&mut target, "stream_end").await;
    until(&mut target, "session_queue").await;
    send_text(&mut source, send).await;
    assert_eq!(until(&mut source, "task_shell_routed").await, receipt);
    assert!(!gateway.state.join("chat_history/bound.json").exists());

    send_text(&mut source, r#"{"type":"clear_history"}"#).await;
    let reset = until(&mut source, "chat_history_reset").await;
    assert_eq!(reset["shellId"], "shell-bound");
    assert_eq!(reset["displayOnly"], true);
    assert_eq!(reset["removedCount"], 2);
    assert_eq!(reset["messages"], serde_json::json!([]));
    assert_eq!(
        until(&mut target, "chat_history_reset").await["messages"],
        serde_json::json!([])
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_scope_reports_verified_reference_and_refuses_wrong_owner_or_corrupt_data() {
    use multicc_core::{js, task_shell::reference};
    let gateway = Gateway::start_native();
    let history = [
        js::from_serde(
            &serde_json::json!({"id":"u","role":"user","content":"source question","turnId":"t"}),
        ),
        js::from_serde(
            &serde_json::json!({"id":"a","role":"assistant","content":"verified source reply","turnId":"t"}),
        ),
    ];
    let mut snapshot = js::to_serde(&reference::snapshot(
        &js::JsValue::from("tsk_source"),
        &history,
        None,
        12_000,
    ));
    let hash = snapshot["hash"].as_str().unwrap().to_owned();
    shell_fixture_row(&gateway, "snapshot", &hash, snapshot.clone());
    shell_fixture_row(
        &gateway,
        "receipt",
        "sr_trace",
        serde_json::json!({"id":"sr_trace",
        "taskId":"tsk_bound","shellId":"shell-bound","contextSeedSnapshotIds":[hash]}),
    );
    let fetch = |id| {
        native_shell_request(
            &gateway,
            "GET",
            &format!("/api/sessions/{id}/context?traceId=sr_trace&includeMessages=1"),
            Value::Null,
        )
    };
    let (status, report) = fetch("bound");
    assert_eq!(status, 200, "{report}");
    assert_eq!(report["sources"][0]["taskId"], "tsk_source");
    assert_eq!(report["sources"][0]["messageCount"], 2);
    assert_eq!(fetch("native").0, 404);
    snapshot["messages"][1]["content"] = serde_json::json!("tampered");
    snapshot["hash"] = serde_json::json!("bad-digest");
    shell_fixture_row(&gateway, "snapshot", "bad-digest", snapshot);
    shell_fixture_row(
        &gateway,
        "receipt",
        "sr_trace",
        serde_json::json!({"id":"sr_trace",
        "taskId":"tsk_bound","shellId":"shell-bound","contextSeedSnapshotIds":["bad-digest"]}),
    );
    let (status, refusal) = fetch("bound");
    assert_eq!(status, 409, "{refusal}");
    assert_eq!(refusal["code"], "snapshot_unverified");
}

#[cfg(unix)]
#[tokio::test]
async fn task_shell_reuses_claude_process_for_consecutive_turns() {
    struct Cleanup(Vec<(u32, String)>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for (pid, birth) in &self.0 {
                if multicc_core::writer_group::birth(*pid).as_deref() == Some(birth.as_str()) {
                    unsafe {
                        libc::kill(-(*pid as i32), libc::SIGKILL);
                    }
                }
            }
        }
    }
    let mut gateway = Gateway::start_native();
    let mut cleanup = Cleanup(Vec::new());
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    for text in ["background-resident", "resident-second"] {
        let started = Instant::now();
        let (status, receipt) = native_shell_request(
            &gateway,
            "POST",
            "/api/task-shells/shell-bound/messages",
            serde_json::json!({"clientMsgId":text,"text":text}),
        );
        assert_eq!(status, 200, "{receipt}; {}", gateway.log());
        until(&mut socket, "stream_start").await;
        until(&mut socket, "stream_end").await;
        let pids = fs::read_to_string(gateway.state.join("claude-pids")).unwrap();
        if let Some(pid) = pids
            .lines()
            .last()
            .and_then(|line| line.parse::<u32>().ok())
        {
            if let Some(birth) = multicc_core::writer_group::birth(pid) {
                if !cleanup.0.iter().any(|(old, _)| *old == pid) {
                    cleanup.0.push((pid, birth));
                }
            }
        }
        if text == "background-resident" {
            assert!(
                started.elapsed() >= Duration::from_millis(800),
                "turn ended before its background task"
            );
            let history =
                fs::read_to_string(gateway.state.join("chat_history/bound.json")).unwrap();
            assert!(
                history.contains("调查完成"),
                "background wake result not saved: {history}"
            );
        }
    }
    let pids = fs::read_to_string(gateway.state.join("claude-pids")).unwrap();
    assert_eq!(
        pids.lines().count(),
        1,
        "process restarted; log: {}",
        gateway.log()
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let file = gateway.state.join("orchestration.sqlite");
        let parked = multicc_core::orchestration_store::Store::open(
            file.to_str().unwrap(),
            None,
            100,
            multicc_core::orchestration_retention::RetentionPolicy::default(),
        )
        .ok()
        .and_then(|mut db| {
            db.request(
                "sessionWorkState",
                &serde_json::json!({"action":"read","sessionId":"bound"}),
            )
            .ok()
        })
        .is_some_and(|snapshot| {
            snapshot["category"]["residentWriter"].is_object()
                && snapshot["category"]["nativeWriter"].is_null()
        });
        if parked {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "resident did not park: {}",
            gateway.log()
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    drop(socket);
    gateway.restart_native();
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    let (status, receipt) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"resident-after-restart","text":"resident-after-restart"}),
    );
    assert_eq!(status, 200, "{receipt}; {}", gateway.log());
    until(&mut socket, "stream_start").await;
    until(&mut socket, "stream_end").await;
    let pids = fs::read_to_string(gateway.state.join("claude-pids")).unwrap();
    if let Some(pid) = pids
        .lines()
        .last()
        .and_then(|line| line.parse::<u32>().ok())
    {
        if let Some(birth) = multicc_core::writer_group::birth(pid) {
            cleanup.0.push((pid, birth));
        }
    }
    assert_eq!(
        pids.lines().count(),
        2,
        "restart should recover and start a new process: {}",
        gateway.log()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_http_delivery_retries_and_conflicts_share_the_chat_receipt() {
    let gateway = Gateway::start_native();
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    let post = |body| {
        native_shell_request(
            &gateway,
            "POST",
            "/api/task-shells/shell-bound/messages",
            body,
        )
    };
    let body = serde_json::json!({"clientMsgId":"http-1","text":"hold"});
    let (status, first) = post(body.clone());
    assert_eq!(status, 200, "{first}");
    let turn = until(&mut socket, "stream_start").await["turnId"].clone();
    until(&mut socket, "stream_event").await;
    gateway.assert_native_process_tree();
    assert_eq!(post(body), (200, first.clone()));
    let retry = format!(
        "/api/task-shells/shell-bound/receipts/{}/retry",
        first["receiptId"].as_str().unwrap()
    );
    assert_eq!(
        native_shell_request(&gateway, "POST", &retry, serde_json::json!({})),
        (200, first)
    );
    let (status, conflict) = post(serde_json::json!({"clientMsgId":"http-1","text":"changed"}));
    assert_eq!(status, 409, "{conflict}");
    assert_eq!(conflict["code"], "idempotency_conflict");
    let (status, stale) = post(
        serde_json::json!({"clientMsgId":"http-cancel","intent":"cancel","text":"","taskId":"tsk_bound","turnId":"wrong"}),
    );
    assert_eq!(status, 409, "{stale}");
    assert_eq!(stale["code"], "stale_control");
    let (status, cancelled) = post(
        serde_json::json!({"clientMsgId":"http-cancel-ok","intent":"cancel","text":"","taskId":"tsk_bound","turnId":turn}),
    );
    assert_eq!(status, 200, "{cancelled}");
    until(&mut socket, "stream_end").await;
}

#[cfg(unix)]
#[tokio::test]
async fn native_http_failed_receipt_retries_after_repair_and_restart() {
    let mut gateway = Gateway::start_native();
    assert_eq!(
        native_shell_request(&gateway, "GET", "/readyz", Value::Null).0,
        200
    );
    let set_bound_cli = |gateway: &Gateway, cli: &str| {
        mutate_native_records(gateway, |rows| {
            let bound = rows.iter_mut().find(|row| row["id"] == "bound").unwrap();
            bound["cli"] = Value::String(cli.to_owned());
        });
    };
    gateway.stop_native();
    set_bound_cli(&gateway, "unsupported-cli");
    gateway.restart_native();
    let (status, rejected) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"retry-repair","text":"after repair"}),
    );
    assert_eq!(status, 409, "{rejected}");
    assert_eq!(rejected["code"], "chat_route_unavailable");
    let receipt = rejected["receiptId"].as_str().unwrap();
    let tasks = multicc_core::task_store::TaskStore::open(
        gateway.state.join("task-shells.sqlite").to_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        tasks.delivery_record("receipt", receipt).unwrap()["status"],
        "failed"
    );
    drop(tasks);
    gateway.stop_native();
    set_bound_cli(&gateway, "claude");
    gateway.restart_native();
    let mut socket = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    until(&mut socket, "session_queue").await;
    let retry = format!("/api/task-shells/shell-bound/receipts/{receipt}/retry");
    let (status, accepted) = native_shell_request(&gateway, "POST", &retry, serde_json::json!({}));
    assert_eq!(status, 200, "{accepted}");
    assert_eq!(accepted["receiptId"], receipt);
    until(&mut socket, "stream_end").await;
    until(&mut socket, "session_queue").await;
    assert_eq!(
        native_shell_request(&gateway, "POST", &retry, serde_json::json!({})),
        (200, accepted)
    );
    let mut replay = gateway
        .connect_with("/ws/chat?session=bound&shell=shell-bound", &[])
        .await;
    let history = until(&mut replay, "chat_history").await;
    assert_eq!(
        history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["content"] == "after repair")
            .count(),
        1
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_http_new_task_materializes_and_injects_verified_reference() {
    use multicc_core::{js, task_shell::reference};
    let mut gateway = Gateway::start_native_with_path("/usr/bin:/bin");
    gateway.stop_native();
    let repo = gateway.dir.join("http-project");
    fs::create_dir(&repo).unwrap();
    let repo = repo.canonicalize().unwrap();
    for args in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "commit",
            "--allow-empty",
            "-m",
            "fixture",
        ],
    ] {
        let output = Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    fs::write(
        gateway.state.join("directories.json"),
        serde_json::json!([{"id":"fixture-dir","path":repo,"baseBranch":"main"}]).to_string(),
    )
    .unwrap();
    shell_fixture_row(
        &gateway,
        "shell",
        "shell-bound",
        serde_json::json!({"id":"shell-bound","sourceSessionId":"bound","dirId":"fixture-dir","currentTaskId":"tsk_bound","defaultTaskId":"tsk_bound","standalone":false,"cursorVersion":0}),
    );
    let history = vec![
        js::from_serde(
            &serde_json::json!({"id":"ref-u","role":"user","content":"reference question","taskId":"tsk_bound","turnId":"ref-t"}),
        ),
        js::from_serde(
            &serde_json::json!({"id":"ref-a","role":"assistant","content":"verified imported context","taskId":"tsk_bound","turnId":"ref-t"}),
        ),
    ];
    fs::create_dir_all(gateway.state.join("chat_history")).unwrap();
    fs::write(
        gateway.state.join("chat_history/bound.json"),
        history
            .iter()
            .map(js::json_stringify_or_undefined)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();
    let expected = reference::snapshot(&js::JsValue::from("tsk_bound"), &history, None, 12_000);
    let fixture = fs::read_to_string(gateway.dir.join("claude-fixture")).unwrap();
    fs::write(gateway.dir.join("claude-fixture"),fixture.replace("        *'\"type\":\"user\"'*)","        *'\"type\":\"user\"'*)\n            printf '%s\\n' \"$line\" >> \"$HOME/provider-input\"" )).unwrap();
    gateway.restart_native_with_path("/usr/bin:/bin");
    let (status, result) = native_shell_request(
        &gateway,
        "POST",
        "/api/task-shells/shell-bound/messages",
        serde_json::json!({"clientMsgId":"new-http","text":"new task","newTask":true,"contextTaskIds":["tsk_bound"]}),
    );
    assert_eq!(status, 200, "{result}");
    let id = result["sessionId"].as_str().unwrap();
    let target = repo.join(".multicc-worktrees").join(id);
    let deadline = Instant::now() + Duration::from_secs(30);
    let input = loop {
        if let Ok(text) = fs::read_to_string(gateway.state.join("provider-input")) {
            // Shell redirection creates the file before printf appends its JSON line.
            if text.ends_with('\n') {
                break text;
            }
        }
        assert!(
            Instant::now() < deadline,
            "provider input did not arrive; accepted={result}; worktree_exists={}; gateway log:\n{}",
            target.is_dir(),
            fs::read_to_string(gateway.dir.join("gateway.log")).unwrap()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(target.is_dir());
    assert!(input.contains("verified imported context"), "{input}");
    assert!(input.contains(
        expected
            .get("hash")
            .and_then(|v| if let js::JsValue::String(s) = v {
                Some(s.to_string_lossy())
            } else {
                None
            })
            .unwrap()
            .as_str()
    ));
    let output = Command::new("git")
        .current_dir(&target)
        .args(["branch", "--show-current"])
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        format!("multicc/{id}")
    );
    let (status, trace) = native_shell_request(
        &gateway,
        "GET",
        &format!(
            "/api/sessions/{id}/context?traceId={}",
            result["receiptId"].as_str().unwrap()
        ),
        Value::Null,
    );
    assert_eq!(status, 200, "{trace}");
    assert_eq!(trace["sources"][0]["taskId"], "tsk_bound");
}

#[cfg(unix)]
#[tokio::test]
async fn native_restart_drains_durable_pending_work_without_a_connected_client() {
    use multicc_core::{orchestration_retention::RetentionPolicy, orchestration_store::Store};
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    let file = gateway.state.join("orchestration.sqlite");
    let mut queue = Store::open(
        file.to_str().unwrap(),
        None,
        100,
        RetentionPolicy::default(),
    )
    .unwrap();
    let request = serde_json::json!({"sessionId":"bound","text":"background recovery","source":"task-shell",
        "idempotencyKey":"restart-receipt","hostAdmission":true,"initialState":{
            "pendingQuestion":null,"activeTurn":null,"category":{"classifyState":"D","recoveryRecordType":null}},
        "options":{"taskId":"tsk_bound","taskSource":"task-shell","taskStart":true,"taskShellReceiptId":"restart-receipt",
            "clientMsgId":"restart-receipt","nativeShellWork":true,"originContinue":true}});
    let result = queue
        .request(
            "scheduleAdmit",
            &serde_json::json!({"expectedRevision":0,"requestJson":request.to_string(),"now":100}),
        )
        .unwrap();
    let result: Value = serde_json::from_str(result["resultJson"].as_str().unwrap()).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    drop(queue);
    assert_eq!(
        multicc_core::orchestration_store::chat_queue_snapshot(&file, "bound")
            .unwrap()
            .get("queued"),
        Some(&multicc_core::js::JsValue::Number(1.0))
    );
    shell_fixture_row(
        &gateway,
        "receipt",
        "restart-receipt",
        serde_json::json!({"id":"restart-receipt","taskId":"tsk_bound",
        "shellId":"shell-bound","status":"accepted","nativeAdmission":true,"result":{"ok":true,"sessionId":"bound","taskId":"tsk_bound","receiptId":"restart-receipt","decision":"continue"},"payload":{"intent":"work","text":"background recovery"}}),
    );
    gateway.restart_native();
    let history = gateway.state.join("chat_history/bound.json");
    let deadline = Instant::now() + Duration::from_secs(8);
    let transcript = loop {
        if let Ok(text) = fs::read_to_string(&history) {
            if text.contains("首次回复") {
                break text;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{}\nqueue={:?}\nadmission={result}\nhistory={:?}",
            fs::read_to_string(gateway.dir.join("gateway.log")).unwrap(),
            multicc_core::orchestration_store::chat_queue_snapshot(&file, "bound"),
            fs::read_to_string(&history)
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert_eq!(transcript.matches("background recovery").count(), 2);
    // Wait for the committed queue release, then prove another restart is inert.
    loop {
        let queue = multicc_core::orchestration_store::chat_queue_snapshot(&file, "bound").unwrap();
        if queue.get("state") == Some(&multicc_core::js::JsValue::from("idle")) {
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    gateway.restart_native();
    assert_eq!(fs::read_to_string(&history).unwrap(), transcript);
}

#[cfg(unix)]
async fn native_frame(socket: &mut Ws, expected_type: &str) -> Value {
    let Message::Text(text) = next_data(socket).await else {
        panic!("expected {expected_type} frame")
    };
    let frame: Value = serde_json::from_str(&text).expect("chat frame JSON");
    assert_eq!(frame["type"], expected_type, "frame {text}");
    assert_eq!(frame["apiVersion"], "v1");
    frame
}

#[cfg(unix)]
async fn native_turn(socket: &mut Ws, prompt: &str, expected: &str) {
    send_text(
        socket,
        &serde_json::json!({"type":"user_message","text":prompt,"clientMsgId":prompt}).to_string(),
    )
    .await;
    let meta = native_frame(socket, "chat_msg_meta").await;
    assert_eq!(meta["message"]["content"], prompt);
    assert_eq!(meta["clientMsgId"], prompt);
    let start = native_frame(socket, "stream_start").await;
    assert_eq!(meta["message"]["turnId"], start["turnId"]);
    let route = native_frame(socket, "provider_route_event").await;
    assert_eq!(route["routePhase"], "selected");
    assert_eq!(route["turnId"], start["turnId"]);
    let answer = native_frame(socket, "assistant").await;
    assert_eq!(answer["message"]["content"][0]["text"], expected);
    assert_eq!(answer["message"]["textSnapshot"], true);
    assert_eq!(answer["providerRouteScope"], "attempt");
    assert_eq!(answer["routeAttemptId"], route["routeAttemptId"]);
    assert_eq!(
        native_frame(socket, "chat_msg_meta").await["role"],
        "assistant"
    );
    native_frame(socket, "result").await;
    assert_eq!(native_frame(socket, "result").await["is_error"], false);
    assert_eq!(
        native_frame(socket, "provider_route_event").await["routePhase"],
        "succeeded"
    );
    assert_eq!(
        native_frame(socket, "stream_end").await["turnId"],
        start["turnId"]
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn production_no_node_chat_runs_replays_and_cancels_real_provider_processes() {
    let gateway = Gateway::start_native();
    let path = "/ws/chat?session=native";
    let mut socket = gateway.connect_with(path, &[]).await;
    let init = native_frame(&mut socket, "system").await;
    assert_eq!(init["subtype"], "init");
    assert_eq!(init["session_id"], "native");
    assert_eq!(init["is_streaming"], false);
    let records = multicc_core::js::to_serde(
        &multicc_core::durable_state::load_or_recover(&gateway.state.join("sessions.json"))
            .unwrap()
            .unwrap(),
    );
    let native_id = records
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "native")
        .unwrap()["cliSessionId"]
        .as_str()
        .unwrap();
    let history = gateway
        .state
        .join(".claude/projects/fixture")
        .join(format!("{native_id}.jsonl"));
    fs::create_dir_all(history.parent().unwrap()).unwrap();
    fs::write(&history, "{\"message\":{\"content\":[{\"type\":\"thinking\",\"thinking\":\" \"},{\"type\":\"text\",\"text\":\"kept\"}]}}\n").unwrap();
    let binary = gateway.dir.join("claude-fixture");
    let script = fs::read_to_string(&binary).unwrap();
    let guard = format!("if /usr/bin/grep -q '\"thinking\"' \"$HOME/.claude/projects/fixture/{native_id}.jsonl\"; then exit 91; fi\nread_configuration=no");
    fs::write(binary, script.replacen("read_configuration=no", &guard, 1)).unwrap();
    text(
        &mut socket,
        r#"{"type":"background_tasks","tasks":[],"apiVersion":"v1"}"#,
    )
    .await;
    text(
        &mut socket,
        r#"{"type":"unattended_state","unattended":null,"apiVersion":"v1"}"#,
    )
    .await;
    text(
        &mut socket,
        r#"{"type":"session_queue","event":"snapshot","state":"idle","queued":0,"items":[],"freezeReason":null,"active":null,"apiVersion":"v1"}"#,
    )
    .await;
    native_turn(&mut socket, "first", "首次回复").await;
    assert_eq!(
        fs::read_to_string(&history).unwrap(),
        "{\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"kept\"}]}}\n"
    );
    native_turn(&mut socket, "second", "沿用上下文").await;
    assert_eq!(
        fs::read_to_string(gateway.state.join("claude-pids"))
            .unwrap()
            .lines()
            .count(),
        1,
        "direct chat must reuse the resident process"
    );
    drop(socket);
    let mut socket = gateway.connect_with(path, &[]).await;
    native_frame(&mut socket, "system").await;
    let page = native_frame(&mut socket, "chat_history").await;
    assert_eq!(page["messages"].as_array().unwrap().len(), 4);
    assert_eq!(page["messages"][1]["content"], "首次回复");
    assert_eq!(page["messages"][3]["content"], "沿用上下文");
    native_frame(&mut socket, "background_tasks").await;
    native_frame(&mut socket, "unattended_state").await;
    native_frame(&mut socket, "session_queue").await;
    send_text(
        &mut socket,
        r#"{"type":"user_message","text":"hold","clientMsgId":"held"}"#,
    )
    .await;
    native_frame(&mut socket, "chat_msg_meta").await;
    let start = native_frame(&mut socket, "stream_start").await;
    let route = native_frame(&mut socket, "provider_route_event").await;
    let event = native_frame(&mut socket, "stream_event").await;
    assert_eq!(event["routeAttemptId"], route["routeAttemptId"]);
    drop(socket);
    let mut socket = gateway.connect_with(path, &[]).await;
    let init = native_frame(&mut socket, "system").await;
    assert_eq!(init["is_streaming"], true);
    assert_eq!(init["turnId"], start["turnId"]);
    assert_eq!(
        init["providerRoute"]["routeAttemptId"],
        route["routeAttemptId"]
    );
    // 重连快照必须和路由事件说出同一条线路的名字与模型：少一个字段，两端就会各自
    // 回落到上一轮定稿的归属，切线后拼出「新线路 + 旧模型」。
    assert_eq!(init["providerRoute"]["providerName"], route["providerName"]);
    assert_eq!(init["providerRoute"]["model"], route["model"]);
    let page = native_frame(&mut socket, "chat_history").await;
    assert_eq!(page["messages"][5]["content"], "等待取消");
    assert_eq!(page["messages"][5]["streaming"], true);
    native_frame(&mut socket, "background_tasks").await;
    native_frame(&mut socket, "unattended_state").await;
    native_frame(&mut socket, "session_queue").await;
    gateway.assert_native_process_tree();
    send_text(
        &mut socket,
        r#"{"type":"cancel","operationId":"cancel-held"}"#,
    )
    .await;
    assert_eq!(
        native_frame(&mut socket, "chat_msg_meta").await["role"],
        "assistant"
    );
    assert_eq!(
        native_frame(&mut socket, "provider_route_event").await["routePhase"],
        "released"
    );
    assert_eq!(
        native_frame(&mut socket, "stream_end").await["turnId"],
        start["turnId"]
    );
    assert_eq!(
        fs::read_to_string(gateway.state.join("interrupted")).unwrap(),
        "cancelled\n"
    );
    send_text(&mut socket, r#"{"type":"user_message","text":"fail"}"#).await;
    native_frame(&mut socket, "chat_msg_meta").await;
    let failed_start = native_frame(&mut socket, "stream_start").await;
    let route = native_frame(&mut socket, "provider_route_event").await;
    let error = native_frame(&mut socket, "error").await;
    assert_eq!(error["code"], "chat_provider_error");
    assert_eq!(error["error"], "fixture upstream timeout");
    assert_eq!(error["routeAttemptId"], route["routeAttemptId"]);
    assert_eq!(
        native_frame(&mut socket, "provider_route_event").await["routePhase"],
        "failed"
    );
    assert_eq!(
        native_frame(&mut socket, "stream_end").await["turnId"],
        failed_start["turnId"]
    );
    let mut replay = gateway.connect_with(path, &[]).await;
    assert_eq!(
        native_frame(&mut replay, "system").await["is_streaming"],
        false
    );
    let history = native_frame(&mut replay, "chat_history").await;
    let cancelled = &history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["cancelled"] == true)
        .expect("cancelled entry");
    assert_eq!(cancelled["content"], "等待取消");
    assert_eq!(cancelled["partial"], true);
    let mut internal = gateway.connect_with("/ws/chat?session=internal", &[]).await;
    text(&mut internal,r#"{"type":"error","error":"Session does not exist.","data":"Session does not exist.\r\n","apiVersion":"v1"}"#).await;
    assert_eq!(next_data(&mut internal).await, Message::Close(None));
}

#[cfg(unix)]
const NATIVE_CODEX: &str = r#"#!/bin/sh
[ -z "${ACCESS_TOKEN:-}" ] || exit 91
printf '%s\n' "$$" > "$HOME/codex-fixture.pid"
[ "$1 $2 $3" = 'app-server --listen stdio://' ] || exit 90
endpoint=
for arg in "$@"; do
    case "$arg" in
        model_providers.multicc_native.base_url=*)
            endpoint=$(printf '%s\n' "$arg" | /usr/bin/sed -n 's/^[^=]*="\([^"]*\)"$/\1/p') ;;
    esac
done
resume=no
while IFS= read -r line; do
    id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"id":\([0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*) printf '{"id":%s,"result":{"userAgent":"codex/0.164.0"}}\n' "$id" ;;
        *'"method":"thread/start"'*)
            printf '{"id":%s,"result":{"thread":{"id":"codex-fixture-thread"}}}\n' "$id" ;;
        *'"method":"thread/resume"'*'"threadId":"codex-fixture-thread"'*)
            resume=yes
            printf '{"id":%s,"result":{"thread":{"id":"codex-fixture-thread"}}}\n' "$id" ;;
        *'"method":"thread/resume"'*)
            printf '{"id":%s,"error":{"message":"no rollout found for thread id"}}\n' "$id" ;;
        *'"method":"turn/start"'*)
            /usr/bin/grep -q '"cliSessionId"[[:space:]]*:[[:space:]]*"codex-fixture-thread"' "$HOME/sessions.json" || exit 92
            printf '{"id":%s,"result":{"turn":{"id":"turn-fixture"}}}\n' "$id"
            printf '%s\n' '{"method":"turn/started","params":{"threadId":"codex-fixture-thread","turn":{"id":"turn-fixture"}}}'
            case "$line" in
                *'"text":"hold"'*|*'\n\nhold"'*) reply='等待取消'; complete=no ;;
                *'"text":"managed"'*|*'\n\nmanaged"'*)
                    [ -n "$endpoint" ] && [ -n "$MULTICC_CODEX_ROUTE_KEY" ] && [ ! -e "$CODEX_HOME/auth.json" ] || exit 93
                    response=$(/usr/bin/curl --noproxy '*' --silent --show-error --max-time 5 -H "Authorization: Bearer $MULTICC_CODEX_ROUTE_KEY" -H 'Content-Type: application/json' -d '{"model":"fixture-model","input":[],"stream":false}' "$endpoint/responses")
                    [ "$response" = '{"echo":"[REDACTED_PROVIDER_ROUTE]","text":"ok"}' ] || exit 94
                    reply='已走托管代理'; complete=yes ;;
                *'"text":"fail"'*|*'\n\nfail"'*)
                    printf '%s\n' '{"method":"turn/completed","params":{"threadId":"codex-fixture-thread","turn":{"id":"turn-fixture","status":"failed","error":{"message":"fixture Codex upstream timeout"}}}}'
                    continue ;;
                *) complete=yes; if [ "$resume" = yes ]; then reply='沿用上下文'; else reply='首次回复'; fi ;;
            esac
            printf '{"method":"item/agentMessage/delta","params":{"threadId":"codex-fixture-thread","itemId":"msg","delta":"%s"}}\n' "$reply"
            [ "$complete" = yes ] || continue
            printf '{"method":"item/completed","params":{"threadId":"codex-fixture-thread","item":{"id":"msg","type":"agentMessage","text":"%s"}}}\n' "$reply"
            printf '%s\n' '{"method":"thread/tokenUsage/updated","params":{"threadId":"codex-fixture-thread","turnId":"turn-fixture","tokenUsage":{"last":{"inputTokens":8,"cachedInputTokens":3,"outputTokens":2}}}}'
            printf '%s\n' '{"method":"turn/completed","params":{"threadId":"codex-fixture-thread","turn":{"id":"turn-fixture","status":"completed"}}}'
            ;;
    esac
done
"#;

#[cfg(unix)]
async fn native_codex_turn(
    socket: &mut Ws,
    prompt: &str,
    expected: &str,
    provider: &str,
    model: &str,
) {
    send_text(
        socket,
        &serde_json::json!({"type":"user_message","text":prompt,"clientMsgId":prompt}).to_string(),
    )
    .await;
    let ack = native_frame(socket, "session_queue").await;
    assert_eq!(ack["event"], "queued");
    assert_eq!(ack["queued"], false);
    assert_eq!(ack["clientMsgId"], prompt);
    assert_eq!(ack["message"], prompt);
    assert_eq!(ack["items"], serde_json::json!([]));
    let meta = native_frame(socket, "chat_msg_meta").await;
    assert_eq!(meta["clientMsgId"], prompt);
    assert_eq!(meta["message"]["content"], prompt);
    assert_eq!(native_frame(socket, "notify").await["state"], "running");
    let start = native_frame(socket, "stream_start").await;
    assert_eq!(meta["message"]["turnId"], start["turnId"]);
    let route = native_frame(socket, "provider_route_event").await;
    assert_eq!(route["routePhase"], "selected");
    assert_eq!(route["protocol"], "openai_responses");
    assert_eq!(route["providerId"], provider);
    assert_eq!(route["model"], model);
    assert_eq!(route["turnId"], start["turnId"]);
    let answer = native_frame(socket, "assistant").await;
    assert_eq!(answer["message"]["content"][0]["text"], expected);
    assert_eq!(answer["routeAttemptId"], route["routeAttemptId"]);
    assert_eq!(
        native_frame(socket, "chat_msg_meta").await["role"],
        "assistant"
    );
    let windows = native_frame(socket, "provider_token_stats").await;
    assert_eq!(windows["routeAttemptId"], route["routeAttemptId"]);
    assert!(windows["windows"]["today"]["turnCount"].as_u64().unwrap() > 0);
    let role = native_frame(socket, "role_token_stats").await;
    assert_eq!(role["role"]["main"]["inputTokens"], 5);
    assert_eq!(role["role"]["mainByProvider"][0]["providerId"], provider);
    assert_eq!(role["role"]["mainByProvider"][0]["model"], model);
    let result = native_frame(socket, "result").await;
    assert_eq!(result["routeAttemptId"], route["routeAttemptId"]);
    assert_eq!(result["usage"]["total_tokens"], 10);
    assert_eq!(result.get("total_cost_usd"), Some(&Value::Null));
    assert_eq!(result["modelAttribution"]["providerId"], provider);
    assert!(result["durationMs"].is_number());
    assert!(result["timeline"]["spans"]
        .as_array()
        .unwrap()
        .iter()
        .any(|span| span["k"] == "output"));
    assert_eq!(
        native_frame(socket, "provider_route_event").await["routePhase"],
        "succeeded"
    );
    assert_eq!(native_frame(socket, "notify").await["state"], "succeeded");
    native_frame(socket, "stream_end").await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_codex_chat_persists_the_thread_reconnects_and_cancels_without_node() {
    use std::os::unix::fs::PermissionsExt;
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    let binary = gateway.dir.join("codex-fixture");
    fs::write(&binary, NATIVE_CODEX).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    let record = |id: &str| {
        serde_json::json!({"id":id,"kind":"chat","type":"gateway",
        "cwd":gateway.dir.join("work"),"cli":"codex-exp"})
    };
    add_native_record(&gateway, record("codex-native"));
    let mut managed = record("codex-managed");
    managed["provider"] = Value::from("fixture-provider");
    add_native_record(&gateway, managed);
    let mut missing = record("codex-missing");
    missing["cliSessionId"] = Value::from("missing-fixture-thread");
    add_native_record(&gateway, missing);
    gateway.restart_native();

    let path = "/ws/chat?session=codex-native";
    let mut socket = gateway.connect_with(path, &[]).await;
    let init = native_frame(&mut socket, "system").await;
    // The record is written with the retired alias on purpose: loading it must
    // fold the lane to `codex`, and every derived frame must speak the live id.
    assert_eq!(init["cli"], "codex");
    assert_eq!(init["cliAvailability"]["codex"]["available"], true);
    assert_eq!(init["providerId"], "codex-official");
    assert_eq!(init["providerName"], "同 Codex 终端");
    assert_eq!(init["effectiveEffort"], "xhigh");
    for frame in ["background_tasks", "unattended_state", "session_queue"] {
        native_frame(&mut socket, frame).await;
    }
    native_codex_turn(
        &mut socket,
        "first",
        "首次回复",
        "codex-official",
        "_default_",
    )
    .await;
    drop(socket);
    gateway.restart_native();
    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(
        native_frame(&mut socket, "system").await["is_streaming"],
        false
    );
    let page = native_frame(&mut socket, "chat_history").await;
    assert_eq!(page["messages"][1]["content"], "首次回复");
    assert_eq!(page["messages"][1]["usage"]["input_tokens"], 5);
    assert_eq!(page["messages"][1]["usage"]["cache_read_input_tokens"], 3);
    assert!(page["messages"][1]["durationMs"].is_number());
    assert!(page["messages"][1]["timeline"]["spans"].is_array());
    assert_eq!(page["tokenUsage"]["consumedInputTokens"], 8);
    for frame in ["background_tasks", "unattended_state", "session_queue"] {
        native_frame(&mut socket, frame).await;
    }
    native_codex_turn(
        &mut socket,
        "second",
        "沿用上下文",
        "codex-official",
        "_default_",
    )
    .await;

    send_text(&mut socket, r#"{"type":"user_message","text":"hold"}"#).await;
    native_frame(&mut socket, "chat_msg_meta").await;
    assert_eq!(
        native_frame(&mut socket, "notify").await["state"],
        "running"
    );
    native_frame(&mut socket, "stream_start").await;
    let selected = native_frame(&mut socket, "provider_route_event").await;
    assert_eq!(selected["protocol"], "openai_responses");
    let active = native_frame(&mut socket, "assistant").await;
    assert_eq!(active["message"]["content"][0]["text"], "等待取消");
    let child_pid: i32 = fs::read_to_string(gateway.state.join("codex-fixture.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    gateway.assert_native_process_tree();
    drop(socket);

    let mut socket = gateway.connect_with(path, &[]).await;
    assert_eq!(
        native_frame(&mut socket, "system").await["is_streaming"],
        true
    );
    let history = native_frame(&mut socket, "chat_history").await;
    let messages = history["messages"].as_array().unwrap();
    assert_eq!(messages.last().unwrap()["content"], "等待取消");
    for frame in ["background_tasks", "unattended_state", "session_queue"] {
        native_frame(&mut socket, frame).await;
    }
    send_text(
        &mut socket,
        r#"{"type":"cancel","operationId":"cancel-codex"}"#,
    )
    .await;
    assert_eq!(
        native_frame(&mut socket, "chat_msg_meta").await["role"],
        "assistant"
    );
    assert_eq!(
        native_frame(&mut socket, "provider_route_event").await["routePhase"],
        "released"
    );
    assert_eq!(
        native_frame(&mut socket, "notify").await["state"],
        "cancelled"
    );
    native_frame(&mut socket, "stream_end").await;
    assert_eq!(unsafe { libc::kill(child_pid, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );

    send_text(&mut socket, r#"{"type":"user_message","text":"fail"}"#).await;
    native_frame(&mut socket, "chat_msg_meta").await;
    assert_eq!(
        native_frame(&mut socket, "notify").await["state"],
        "running"
    );
    native_frame(&mut socket, "stream_start").await;
    native_frame(&mut socket, "provider_route_event").await;
    let error = native_frame(&mut socket, "error").await;
    assert_eq!(error["code"], "chat_provider_error");
    assert_eq!(error["error"], "fixture Codex upstream timeout");
    assert_eq!(
        native_frame(&mut socket, "provider_route_event").await["routePhase"],
        "failed"
    );
    native_frame(&mut socket, "stream_end").await;

    let mut managed = gateway
        .connect_with("/ws/chat?session=codex-managed", &[])
        .await;
    for frame in [
        "system",
        "background_tasks",
        "unattended_state",
        "session_queue",
    ] {
        native_frame(&mut managed, frame).await;
    }
    send_text(
        &mut managed,
        r#"{"type":"user_message","text":"do not start"}"#,
    )
    .await;
    assert_eq!(
        native_frame(&mut managed, "error").await["code"],
        "chat_provider_unavailable"
    );

    let mut missing = gateway
        .connect_with("/ws/chat?session=codex-missing", &[])
        .await;
    for frame in [
        "system",
        "background_tasks",
        "unattended_state",
        "session_queue",
    ] {
        native_frame(&mut missing, frame).await;
    }
    send_text(
        &mut missing,
        r#"{"type":"user_message","text":"resume existing thread"}"#,
    )
    .await;
    for frame in [
        "chat_msg_meta",
        "notify",
        "stream_start",
        "provider_route_event",
    ] {
        native_frame(&mut missing, frame).await;
    }
    let error = native_frame(&mut missing, "error").await;
    assert!(error["error"]
        .as_str()
        .unwrap()
        .contains("no rollout found for thread id"));
    assert_eq!(
        native_frame(&mut missing, "provider_route_event").await["routePhase"],
        "failed"
    );
    native_frame(&mut missing, "stream_end").await;
    let records =
        multicc_core::durable_state::load_or_recover(&gateway.state.join("sessions.json"))
            .unwrap()
            .unwrap();
    let records = multicc_core::js::to_serde(&records);
    let stored = records
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["id"] == "codex-missing")
        .unwrap();
    assert_eq!(stored["cliSessionId"], "missing-fixture-thread");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_codex_managed_provider_routes_through_real_websocket() {
    use axum::{http::HeaderMap, routing::post, Router};
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    const KEY: &str = "fixture-unshared-provider-credential";
    let requests = Arc::new(AtomicUsize::new(0));
    let upstream_count = requests.clone();
    let upstream = Router::new().route(
        "/v1/responses",
        post(
            move |headers: HeaderMap, axum::Json(body): axum::Json<Value>| {
                let requests = upstream_count.clone();
                async move {
                    assert_eq!(headers["authorization"], format!("Bearer {KEY}"));
                    assert_eq!(body["model"], "fixture-model");
                    requests.fetch_add(1, Ordering::Relaxed);
                    (
                        [("content-type", "application/json")],
                        format!("{{\"echo\":\"{KEY}\",\"text\":\"ok\"}}"),
                    )
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let upstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let mut gateway = Gateway::start_native();
    gateway.stop_native();
    let binary = gateway.dir.join("codex-fixture");
    fs::write(&binary, NATIVE_CODEX).unwrap();
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
    // `codex` is the App Server chat lane; the old `codex exec` chat records no
    // longer have an engine to run (the lane was deleted).
    add_native_record(
        &gateway,
        serde_json::json!({
            "id":"codex-fixed","kind":"chat","type":"gateway",
            "cwd":gateway.dir.join("work"),"cli":"codex","provider":"provider-fixture"
        }),
    );
    fs::write(gateway.state.join("providers.json"), serde_json::json!([{
        "id":"provider-fixture","appType":"codex","name":"托管线路","settingsConfig":{
            "auth":{"OPENAI_API_KEY":KEY},
            "config":format!("model = \"fixture-model\"\nmodel_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"http://{endpoint}/v1\"\nwire_api = \"responses\"\n")
        }
    }]).to_string()).unwrap();
    gateway.restart_native();

    let mut routed = gateway
        .connect_with("/ws/chat?session=codex-fixed", &[])
        .await;
    let init = native_frame(&mut routed, "system").await;
    assert_eq!(init["providerName"], "托管线路");
    assert_eq!(init["effectiveModel"], "fixture-model");
    until(&mut routed, "session_queue").await;
    native_codex_turn(
        &mut routed,
        "managed",
        "已走托管代理",
        "provider-fixture",
        "fixture-model",
    )
    .await;
    assert_eq!(requests.load(Ordering::Relaxed), 1);
    let history = fs::read_to_string(gateway.state.join("chat_history/codex-fixed.json")).unwrap();
    assert!(history.contains("已走托管代理"));
    assert!(!history.contains(KEY));
    upstream.abort();
}

#[cfg(unix)]
async fn until(socket: &mut Ws, expected: &str) -> Value {
    for _ in 0..64 {
        let Message::Text(frame) = next_data(socket).await else {
            panic!("expected {expected}");
        };
        let value: Value = serde_json::from_str(&frame).unwrap();
        if value["type"] == expected {
            return value;
        }
        assert_ne!(value["type"], "error", "{value}");
    }
    panic!("expected {expected}");
}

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
    let intent_calls_h = intent_calls.clone();
    let tag_calls_h = tag_calls.clone();
    let aux_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let aux_origin = format!("http://{}", aux_listener.local_addr().unwrap());
    let aux_app = Router::new().route(
        "/v1/messages",
        post(move |Json(payload): Json<Value>| {
            let intent_calls = intent_calls_h.clone();
            let tag_calls = tag_calls_h.clone();
            async move {
                let system = payload["system"].as_str().unwrap_or("");
                let text = if system.contains("任务归档器") {
                    tag_calls.fetch_add(1, Ordering::SeqCst);
                    r#"{"tasks":[{"id":"tsk_bound","title":"重构订单导出接口","module":"服务端","areas":["native/gateway/src/app"]}]}"#
                } else {
                    let n = intent_calls.fetch_add(1, Ordering::SeqCst);
                    if n == 0 {
                        r#"{"goal":"重构订单导出接口","phase":"done","goalState":"achieved"}"#
                    } else {
                        r#"{"goal":"试图覆盖的新目标","phase":"done","goalState":"achieved"}"#
                    }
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
