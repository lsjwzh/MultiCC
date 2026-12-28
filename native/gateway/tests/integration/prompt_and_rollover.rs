//! End-to-end wire-payload contract tests for:
//! - P0: `host_prompts::EXECUTION_EFFICIENCY` injection across Claude & Codex
//!   without overwriting Codex `developerInstructions` or busting hot caches.
//! - P0: Per-native-thread `[Curated Memory]` deduplication & `[AutoCommit]`
//!   slimming / accurate ON<->OFF transitions / failed-turn non-poisoning.
//! - P1 (Strategy A): Request-level context watermark persistence & cache-aligned
//!   idle opportunistic auto-rollover (preserving other CLIs' `cliStates`).
//!
//! These tests drive the real `multicc-standalone` binary with fake `claude`
//! and `codex` executables that record every wire frame they receive, ensuring
//! future refactors cannot silently disconnect prompt steering, dedup, or
//! rollover again.

#[cfg(unix)]
use crate::common;

#[cfg(unix)]
mod wire_contracts {
    use super::common;
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{json, Value};
    use std::{
        fs,
        io::{Read, Write},
        net::TcpStream,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        process::{Child, Command, Stdio},
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{client::IntoClientRequest, Message},
    };

    const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
    const TOKEN: &str = "prompt-rollover-test-token";

    const FAKE_CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' "$*" >> "$HOME/claude-argv.log"
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*)
            printf '%s\n' "$line" >> "$HOME/claude-init.jsonl"
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"subtype":"interrupt"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"subtype":"mcp_set_servers"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"added":[],"removed":[],"errors":{}}}}\n' "$id"
            ;;
        *'"type":"user"'*)
            printf '%s\n' "$line" >> "$HOME/claude-prompts.jsonl"
            case "$line" in
                *'fail-alpha-deployment'*)
                    printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["simulated upstream failure"]}'
                    ;;
                *)
                    printf '%s\n' '{"type":"assistant","message":{"id":"msg_req_1","model":"claude-sonnet-4-6","usage":{"input_tokens":5000,"cache_read_input_tokens":30000,"cache_creation_input_tokens":0,"output_tokens":200},"content":[{"type":"text","text":"step1 "}]}}'
                    printf '%s\n' '{"type":"assistant","message":{"id":"msg_req_2","model":"claude-sonnet-4-6","usage":{"input_tokens":1000,"cache_read_input_tokens":74000,"cache_creation_input_tokens":0,"output_tokens":300},"content":[{"type":"text","text":"done"}]}}'
                    printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0.01,"usage":{"input_tokens":6000,"cache_read_input_tokens":104000,"cache_creation_input_tokens":0,"output_tokens":500}}'
                    ;;
            esac
            ;;
    esac
done
"#;

    const FAKE_CODEX: &str = r#"#!/bin/sh
seq_file="$HOME/codex-thread-seq"
while IFS= read -r line; do
    id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
    case "$line" in
        *'"method":"initialize"'*)
            printf '{"id":%s,"result":{"userAgent":"codex/0.174.0"}}\n' "$id"
            ;;
        *'"method":"thread/start"'*)
            printf '%s\n' "$line" >> "$HOME/codex-threads.jsonl"
            n=0
            if [ -f "$seq_file" ]; then
                n=$(/bin/cat "$seq_file")
            fi
            n=$((n + 1))
            printf '%s' "$n" > "$seq_file"
            tid="codex-thread-$n"
            printf '{"id":%s,"result":{"thread":{"id":"%s"}}}\n' "$id" "$tid"
            ;;
        *'"method":"thread/resume"'*)
            printf '%s\n' "$line" >> "$HOME/codex-threads.jsonl"
            tid=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
            printf '{"id":%s,"result":{"thread":{"id":"%s"}}}\n' "$id" "$tid"
            ;;
        *'"method":"turn/start"'*)
            printf '%s\n' "$line" >> "$HOME/codex-turns.jsonl"
            tid=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"threadId":"\([^"]*\)".*/\1/p')
            printf '{"id":%s,"result":{"turn":{"id":"turn-1"}}}\n' "$id"
            printf '{"method":"turn/started","params":{"threadId":"%s","turn":{"id":"turn-1"}}}\n' "$tid"
            printf '{"method":"item/agentMessage/delta","params":{"threadId":"%s","itemId":"m1","delta":"ok"}}\n' "$tid"
            printf '{"method":"item/completed","params":{"threadId":"%s","item":{"id":"m1","type":"agentMessage","text":"ok"}}}\n' "$tid"
            printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"%s","turnId":"turn-1","tokenUsage":{"modelContextWindow":258400,"last":{"inputTokens":80000,"cachedInputTokens":78000,"outputTokens":200}}}}\n' "$tid"
            printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"%s","turnId":"turn-1","tokenUsage":{"modelContextWindow":258400,"last":{"inputTokens":83000,"cachedInputTokens":81000,"outputTokens":250}}}}\n' "$tid"
            printf '{"method":"thread/tokenUsage/updated","params":{"threadId":"%s","turnId":"turn-1","tokenUsage":{"modelContextWindow":258400,"last":{"inputTokens":85000,"cachedInputTokens":84000,"outputTokens":300}}}}\n' "$tid"
            printf '{"method":"turn/completed","params":{"threadId":"%s","turn":{"id":"turn-1","status":"completed"}}}\n' "$tid"
            ;;
    esac
done
"#;

    fn unique(tag: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "multicc-prompt-rollover-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_ok(cwd: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(cwd)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    struct Harness {
        dir: PathBuf,
        state: PathBuf,
        claude_bin: PathBuf,
        codex_bin: PathBuf,
        port: u16,
        child: Option<Child>,
    }

    impl Harness {
        fn start(tag: &str) -> Self {
            let dir = unique(tag);
            let state = dir.join("state");
            let repo = dir.join("repo");
            let mem_shared = state.join("memories").join("dir-1").join("_shared");
            fs::create_dir_all(&mem_shared).unwrap();
            fs::create_dir_all(&repo).unwrap();
            git_ok(&repo, &["init", "-b", "main"]);
            fs::write(repo.join("README.md"), "init\n").unwrap();
            git_ok(&repo, &["add", "README.md"]);
            git_ok(&repo, &["commit", "-m", "initial"]);
            let repo = repo.canonicalize().unwrap();

            fs::write(
                state.join("directories.json"),
                json!([{"id": "dir-1", "path": repo, "baseBranch": "main"}]).to_string(),
            )
            .unwrap();
            fs::write(state.join("sessions.json"), "[]").unwrap();
            fs::write(
                mem_shared.join("MEMORY.md"),
                "- [rule] alpha deployment workflow: never restart multicc automatically.\n\n- [rule] postgres schema migration: always snapshot volumes first.\n",
            )
            .unwrap();

            let claude_bin = dir.join("claude-fixture");
            fs::write(&claude_bin, FAKE_CLAUDE).unwrap();
            fs::set_permissions(&claude_bin, fs::Permissions::from_mode(0o700)).unwrap();

            let codex_bin = dir.join("codex-fixture");
            fs::write(&codex_bin, FAKE_CODEX).unwrap();
            fs::set_permissions(&codex_bin, fs::Permissions::from_mode(0o700)).unwrap();

            let mut harness = Self {
                dir,
                state,
                claude_bin,
                codex_bin,
                port: 0,
                child: None,
            };
            harness.boot();
            harness
        }

        fn boot(&mut self) {
            let log_path = self.dir.join("gateway.log");
            let _ = fs::remove_file(&log_path);
            let log = fs::File::create(&log_path).unwrap();
            let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
            let mut command = Command::new(GATEWAY_BIN);
            command
                .arg("serve")
                .arg("--cwd")
                .arg(&self.dir)
                .arg("--no-node")
                .arg("--ephemeral-loopback")
                .env_clear()
                .env("ACCESS_TOKEN", TOKEN)
                .env("PATH", path_env)
                .env("HOME", &self.state)
                .env("MULTICC_DATA_DIR", &self.state)
                .env("MULTICC_CLAUDE_BIN", &self.claude_bin)
                .env("MULTICC_CODEX_BIN", &self.codex_bin)
                .env("CODEX_BIN", &self.codex_bin)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(log));
            common::configure_gateway_command(&mut command);
            let child = command.spawn().expect("spawn standalone gateway");
            self.child = Some(child);

            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let log_text = fs::read_to_string(&log_path).unwrap_or_default();
                if let Some(port) = log_text.lines().find_map(|line| {
                    line.split("listening on 127.0.0.1:")
                        .nth(1)?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                }) {
                    self.port = port;
                    break;
                }
                assert!(
                    self.child.as_mut().unwrap().try_wait().unwrap().is_none()
                        && Instant::now() < deadline,
                    "{log_text}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            loop {
                if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.port)) {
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
                    self.child.as_mut().unwrap().try_wait().unwrap().is_none()
                        && Instant::now() < deadline,
                    "{}",
                    fs::read_to_string(&log_path).unwrap_or_default()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        }

        fn stop(&mut self) {
            if let Some(mut child) = self.child.take() {
                common::terminate_gateway_child(&mut child);
            }
        }

        fn send_json(&self, method: &str, path: &str, body: &Value) -> Value {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let payload = body.to_string();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let text = String::from_utf8_lossy(&raw);
            let (_, body) = text.split_once("\r\n\r\n").expect("HTTP response");
            serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON: {e}: {text}"))
        }

        fn read_session_record(&self, sid: &str) -> Value {
            let file = self.state.join("sessions.json");
            let data = multicc_core::durable_state::load_or_recover(&file)
                .unwrap()
                .map(|v| multicc_core::js::to_serde(&v))
                .unwrap_or_else(|| Value::Array(Vec::new()));
            data.as_array()
                .expect("sessions.json array")
                .iter()
                .find(|row| row["id"] == sid)
                .cloned()
                .unwrap_or_else(|| panic!("session {sid} missing in {data}"))
        }

        fn mutate_session_record(&self, sid: &str, f: impl FnOnce(&mut Value)) {
            let file = self.state.join("sessions.json");
            let mut data = multicc_core::durable_state::load_or_recover(&file)
                .unwrap()
                .map(|v| multicc_core::js::to_serde(&v))
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let row = data
                .as_array_mut()
                .expect("sessions.json array")
                .iter_mut()
                .find(|row| row["id"] == sid)
                .expect("session exists");
            f(row);
            multicc_core::durable_state::save(
                &file,
                "sessions",
                &multicc_core::js::from_serde(&data),
            )
            .unwrap();
        }
    }

    impl Drop for Harness {
        fn drop(&mut self) {
            self.stop();
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    async fn run_ws_turn(h: &Harness, sid: &str, text: &str, client_msg_id: &str) -> Vec<Value> {
        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", h.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        // Wait for full connect handshake including initial `session_queue` snapshot.
        loop {
            let msg = tokio::time::timeout(Duration::from_secs(15), socket.next())
                .await
                .expect("init timeout")
                .expect("ws stream")
                .expect("ws ok");
            if let Message::Text(raw) = msg {
                let frame: Value = serde_json::from_str(&raw).unwrap();
                if frame["type"] == "session_queue" && frame["event"] == "snapshot" {
                    break;
                }
            }
        }
        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": text,
                    "clientMsgId": client_msg_id,
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut frames = Vec::new();
        let mut saw_stream_start = false;
        let mut saw_stream_end = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let msg = match tokio::time::timeout(Duration::from_secs(15), socket.next()).await {
                Ok(Some(Ok(msg))) => msg,
                other => {
                    let log = fs::read_to_string(h.dir.join("gateway.log")).unwrap_or_default();
                    panic!(
                        "turn failed ({client_msg_id}): {other:?}\nframes={frames:#?}\nlog:\n{log}"
                    );
                }
            };
            if let Message::Text(raw) = msg {
                let frame: Value = serde_json::from_str(&raw).unwrap();
                if frame["type"] == "stream_start" {
                    saw_stream_start = true;
                }
                if frame["type"] == "stream_end" {
                    saw_stream_end = true;
                }
                let idle_after_end =
                    saw_stream_end && frame["type"] == "session_queue" && frame["state"] == "idle";
                let pre_stream_err = !saw_stream_start && frame["type"] == "error";
                frames.push(frame);
                if idle_after_end || pre_stream_err {
                    break;
                }
            }
        }
        assert!(
            saw_stream_start,
            "turn {client_msg_id} never started stream; frames={frames:#?}"
        );
        let _ = socket.close(None).await;
        frames
    }

    fn read_jsonl(path: &Path) -> Vec<Value> {
        fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn claude_prompt_text(frame: &Value) -> String {
        let content = &frame["message"]["content"];
        if let Some(s) = content.as_str() {
            return s.to_owned();
        }
        content
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    #[tokio::test]
    async fn claude_wire_contract_efficiency_dedup_autocommit_toggle_and_idle_rollover() {
        let mut h = Harness::start("claude-wire");
        let created = h.send_json(
            "POST",
            "/api/directories/dir-1/sessions",
            &json!({
                "kind": "chat",
                "cli": "claude",
                "autoCommit": true,
                "rolePrompt": "Senior Rust reviewer",
            }),
        );
        let sid = created["id"].as_str().unwrap().to_owned();

        // Turn 1: fresh Claude thread.
        run_ws_turn(&h, &sid, "check alpha deployment", "c-1").await;
        let original_claude_id = h.read_session_record(&sid)["cliSessionId"]
            .as_str()
            .unwrap()
            .to_owned();

        let inits = read_jsonl(&h.state.join("claude-init.jsonl"));
        assert!(!inits.is_empty(), "expected Claude initialize frame");
        let append_sys = inits[0]["request"]["appendSystemPrompt"]
            .as_str()
            .expect("appendSystemPrompt must be sent on initialize");
        assert!(
            append_sys.contains("Senior Rust reviewer"),
            "rolePrompt missing from appendSystemPrompt: {append_sys}"
        );
        assert!(
            append_sys.contains("[Execution efficiency - batch calls & scope reads]"),
            "EXECUTION_EFFICIENCY missing from Claude appendSystemPrompt: {append_sys}"
        );
        assert!(
            append_sys.contains("Run non-interactive commands to completion"),
            "non-interactive completion rule missing: {append_sys}"
        );

        let prompts = read_jsonl(&h.state.join("claude-prompts.jsonl"));
        assert_eq!(prompts.len(), 1);
        let p1 = claude_prompt_text(&prompts[0]);
        assert!(
            p1.contains("[AutoCommit status as of this message]"),
            "Turn 1 should receive full AUTO_ON: {p1}"
        );
        assert!(
            p1.contains("[Curated Memory]") && p1.contains("alpha deployment workflow"),
            "Turn 1 should receive matched curated memory: {p1}"
        );

        let rec1 = h.read_session_record(&sid);
        assert_eq!(
            rec1["lastContextUsage"]["lastRequest"]["contextTokens"],
            75000
        );
        assert_eq!(
            rec1["lastContextUsage"]["firstRequest"]["contextTokens"],
            35000
        );
        assert_eq!(rec1["lastContextUsage"]["requestCount"], 2);
        assert!(
            !rec1["nativePromptLedger"]["deliveredMemoryHashes"]
                .as_array()
                .unwrap()
                .is_empty(),
            "nativePromptLedger must record delivered memory hashes"
        );

        // Turn 2: immediate follow-up on same thread (hot cache -> no rollover, dedup active).
        run_ws_turn(&h, &sid, "continue alpha deployment", "c-2").await;
        let prompts = read_jsonl(&h.state.join("claude-prompts.jsonl"));
        assert_eq!(prompts.len(), 2);
        let p2 = claude_prompt_text(&prompts[1]);
        assert!(
            p2.contains("[AutoCommit status: ON]")
                && !p2.contains("[AutoCommit status as of this message]"),
            "Turn 2 must use compact AutoCommit status: {p2}"
        );
        assert!(
            !p2.contains("[Curated Memory]"),
            "Turn 2 must deduplicate unchanged curated memory: {p2}"
        );
        assert_eq!(
            h.read_session_record(&sid)["cliSessionId"],
            original_claude_id
        );

        // Turn 3: toggle AutoCommit OFF and ask about postgres schema migration.
        let patched = h.send_json(
            "PATCH",
            &format!("/api/sessions/{sid}"),
            &json!({ "autoCommit": false }),
        );
        assert_eq!(patched["autoCommit"], json!(false));
        run_ws_turn(&h, &sid, "check postgres schema migration", "c-3").await;
        let prompts = read_jsonl(&h.state.join("claude-prompts.jsonl"));
        assert_eq!(prompts.len(), 3);
        let p3 = claude_prompt_text(&prompts[2]);
        assert!(
            p3.contains("currently OFF"),
            "Turn 3 after ON->OFF toggle must emit full AUTO_OFF: {p3}"
        );
        assert!(
            p3.contains("postgres schema migration") && !p3.contains("alpha deployment workflow"),
            "Turn 3 must deliver ONLY newly matched postgres memory: {p3}"
        );

        // Turn 4: simulate 70 minutes idle (> 65m Claude cache TTL) with 75K context,
        // and verify another CLI's `cliStates` entry is preserved during Strategy A rollover.
        h.stop();
        h.mutate_session_record(&sid, |row| {
            let now_ms = row["lastContextUsage"]["atMs"].as_i64().unwrap();
            row["lastContextUsage"]["atMs"] = json!(now_ms - 70 * 60 * 1000);
            row["cliStates"] = json!({
                "claude": { "cliSessionId": original_claude_id },
                "codex": { "cliSessionId": "preserved-codex-thread-id" }
            });
        });
        h.boot();

        let frames4 = run_ws_turn(&h, &sid, "morning check alpha deployment", "c-4").await;
        assert!(
            frames4.iter().any(|f| f["type"] == "native_context_rotated"
                && f["automatic"] == true
                && f["trigger"] == "idle_cache_expired"),
            "expected automatic idle rollover event: {frames4:#?}"
        );

        let rec4 = h.read_session_record(&sid);
        let rotated_claude_id = rec4["cliSessionId"].as_str().unwrap().to_owned();
        assert_ne!(
            rotated_claude_id, original_claude_id,
            "Strategy A must allocate a fresh Claude session UUID"
        );
        assert_eq!(
            rec4["cliStates"]["codex"]["cliSessionId"], "preserved-codex-thread-id",
            "Strategy A must NOT wipe other CLIs' cliStates"
        );
        assert!(
            rec4["pendingCliHandoff"].is_null() && rec4["lastCliHandoff"].is_object(),
            "pendingCliHandoff must be consumed into lastCliHandoff after turn succeeds"
        );

        let prompts = read_jsonl(&h.state.join("claude-prompts.jsonl"));
        assert_eq!(prompts.len(), 4);
        let p4 = claude_prompt_text(&prompts[3]);
        assert!(
            p4.contains("[MultiCC context checkpoint v1]")
                && p4.contains("idle past its prompt cache window"),
            "Rotated turn must carry idle-rollover checkpoint: {p4}"
        );
        assert!(
            p4.contains("[Curated Memory]") && p4.contains("alpha deployment workflow"),
            "Rotated fresh native thread must re-deliver curated memory: {p4}"
        );
        assert!(
            !p4.contains("[Task context reference]"),
            "Task-bound rotated turn must NOT double-inject own session history alongside checkpoint: {p4}"
        );
    }

    #[tokio::test]
    async fn codex_wire_contract_first_turn_efficiency_no_config_override_dedup_and_idle_rollover()
    {
        let mut h = Harness::start("codex-wire");
        let created = h.send_json(
            "POST",
            "/api/directories/dir-1/sessions",
            &json!({
                "kind": "chat",
                "cli": "codex",
                "rolePrompt": "Codex specialist",
            }),
        );
        let sid = created["id"].as_str().unwrap().to_owned();

        // Turn 1: fresh Codex thread.
        let frames1 = run_ws_turn(&h, &sid, "check alpha deployment", "x-1").await;

        let threads = read_jsonl(&h.state.join("codex-threads.jsonl"));
        assert_eq!(
            threads.len(),
            1,
            "expected thread/start frame; ws frames={frames1:#?}"
        );
        assert_eq!(threads[0]["method"], "thread/start");
        assert!(
            threads[0]["params"].get("developerInstructions").is_none(),
            "Codex must NOT pass developerInstructions (would overwrite user config.toml)"
        );

        let turns = read_jsonl(&h.state.join("codex-turns.jsonl"));
        assert_eq!(turns.len(), 1);
        let t1 = turns[0]["params"]["input"][0]["text"].as_str().unwrap();
        assert!(
            t1.contains("[Execution efficiency - batch calls & scope reads]"),
            "Codex Turn 1 must receive EXECUTION_EFFICIENCY: {t1}"
        );
        assert!(
            t1.contains("[Role prompt]") && t1.contains("Codex specialist"),
            "Codex Turn 1 must preserve rolePrompt: {t1}"
        );
        assert!(
            t1.contains("[Curated Memory]") && t1.contains("alpha deployment workflow"),
            "Codex Turn 1 must receive curated memory: {t1}"
        );

        let rec1 = h.read_session_record(&sid);
        assert_eq!(rec1["cliSessionId"], "codex-thread-1");
        // 3 requests of 80K/83K/85K -> single-request watermark is 85K (NOT 248K sum!).
        assert_eq!(
            rec1["lastContextUsage"]["lastRequest"]["contextTokens"],
            85000
        );
        assert_eq!(
            rec1["lastContextUsage"]["firstRequest"]["contextTokens"],
            80000
        );
        assert_eq!(rec1["lastContextUsage"]["requestCount"], 3);

        // Turn 2: immediate follow-up -> resume same thread, no duplicate efficiency/role/memory.
        run_ws_turn(&h, &sid, "continue alpha deployment", "x-2").await;
        let threads = read_jsonl(&h.state.join("codex-threads.jsonl"));
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[1]["method"], "thread/resume");
        assert_eq!(threads[1]["params"]["threadId"], "codex-thread-1");

        let turns = read_jsonl(&h.state.join("codex-turns.jsonl"));
        assert_eq!(turns.len(), 2);
        let t2 = turns[1]["params"]["input"][0]["text"].as_str().unwrap();
        assert!(
            !t2.contains("[Execution efficiency"),
            "Turn 2 must not repeat efficiency: {t2}"
        );
        assert!(
            !t2.contains("[Role prompt]"),
            "Turn 2 must not repeat role prompt: {t2}"
        );
        assert!(
            !t2.contains("[Curated Memory]"),
            "Turn 2 must deduplicate memory: {t2}"
        );

        // Turn 3: 60 minutes idle -> must PROTECT Codex's observed 60m hot cache (NO rollover!).
        h.stop();
        h.mutate_session_record(&sid, |row| {
            let now_ms = row["lastContextUsage"]["atMs"].as_i64().unwrap();
            row["lastContextUsage"]["atMs"] = json!(now_ms - 60 * 60 * 1000);
        });
        h.boot();

        run_ws_turn(&h, &sid, "hourly alpha deployment", "x-3").await;
        let threads = read_jsonl(&h.state.join("codex-threads.jsonl"));
        assert_eq!(threads.len(), 3);
        assert_eq!(
            threads[2]["method"], "thread/resume",
            "60m idle on Codex must keep hot thread (threshold is 90m)"
        );
        assert_eq!(
            h.read_session_record(&sid)["cliSessionId"],
            "codex-thread-1"
        );

        // Turn 4: 100 minutes idle (> 90m Codex threshold) with 85K context -> Strategy A rolls over!
        h.stop();
        h.mutate_session_record(&sid, |row| {
            let now_ms = row["lastContextUsage"]["atMs"].as_i64().unwrap();
            row["lastContextUsage"]["atMs"] = json!(now_ms - 100 * 60 * 1000);
            row["cliStates"] = json!({
                "codex": { "cliSessionId": "codex-thread-1" },
                "claude": { "cliSessionId": "preserved-claude-uuid" }
            });
        });
        h.boot();

        run_ws_turn(&h, &sid, "overnight alpha deployment", "x-4").await;
        let threads = read_jsonl(&h.state.join("codex-threads.jsonl"));
        assert_eq!(threads.len(), 4);
        assert_eq!(
            threads[3]["method"], "thread/start",
            "100m idle with 85K context must start a fresh Codex thread"
        );

        let rec4 = h.read_session_record(&sid);
        assert_eq!(rec4["cliSessionId"], "codex-thread-2");
        assert_eq!(
            rec4["cliStates"]["claude"]["cliSessionId"], "preserved-claude-uuid",
            "Codex Strategy A rollover must preserve Claude's cliStates"
        );

        let turns = read_jsonl(&h.state.join("codex-turns.jsonl"));
        assert_eq!(turns.len(), 4);
        let t4 = turns[3]["params"]["input"][0]["text"].as_str().unwrap();
        assert!(
            t4.contains("[MultiCC context checkpoint v1]"),
            "Turn 4 missing checkpoint: {t4}"
        );
        assert!(
            t4.contains("[Execution efficiency - batch calls & scope reads]"),
            "Fresh rotated Codex thread must re-inject EXECUTION_EFFICIENCY: {t4}"
        );
        assert!(
            t4.contains("[Role prompt]") && t4.contains("Codex specialist"),
            "Fresh rotated Codex thread must re-inject rolePrompt: {t4}"
        );
        assert!(
            t4.contains("[Curated Memory]") && t4.contains("alpha deployment workflow"),
            "Fresh rotated Codex thread must re-deliver curated memory: {t4}"
        );
        assert!(
            !t4.contains("[Task context reference]"),
            "Task-bound rotated Codex turn must NOT double-inject own session history: {t4}"
        );
    }

    #[tokio::test]
    async fn failed_turn_never_poisons_prompt_ledger() {
        let h = Harness::start("failed-ledger");
        let created = h.send_json(
            "POST",
            "/api/directories/dir-1/sessions",
            &json!({
                "kind": "chat",
                "cli": "claude",
                "autoCommit": true,
            }),
        );
        let sid = created["id"].as_str().unwrap().to_owned();

        // Turn 1 fails -> ledger must NOT be committed.
        run_ws_turn(&h, &sid, "fail-alpha-deployment", "f-1").await;
        let rec_failed = h.read_session_record(&sid);
        assert!(
            rec_failed["nativePromptLedger"].is_null(),
            "Failed turn must never commit nativePromptLedger: {rec_failed}"
        );

        // Turn 2 retry succeeds -> must STILL receive full AUTO_ON and curated memory!
        run_ws_turn(&h, &sid, "retry alpha deployment", "f-2").await;
        let prompts = read_jsonl(&h.state.join("claude-prompts.jsonl"));
        assert_eq!(prompts.len(), 2);
        let p2 = claude_prompt_text(&prompts[1]);
        assert!(
            p2.contains("[AutoCommit status as of this message]"),
            "Retry after failed Turn 1 must still receive full AUTO_ON: {p2}"
        );
        assert!(
            p2.contains("[Curated Memory]") && p2.contains("alpha deployment workflow"),
            "Retry after failed Turn 1 must still receive curated memory: {p2}"
        );
    }
}
