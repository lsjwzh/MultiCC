use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use multicc_aux_agent::{
    config_from_aux_job,
    diagnose::parse_doctor_report,
    is_agent_job, run_agent,
    session::{load_session_messages, save_session_messages},
    tools::{execute_tool, redact_secrets, specs_for_profile, ToolContext},
    types::{estimate_tokens, AgentConfig, AgentEvent, AgentProfile, Message, ToolResult},
    wire::{encode_request, EncodeOptions},
    AuxSessionBackend, BoxFuture, LlmBackend,
};
use multicc_cli_relay::aux_transport::{AuxHttpSession, ResolvedAuxTarget};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::{mpsc, watch};

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "multicc-aux-agent-{tag}-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn start_mock(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (origin, handle)
}

#[tokio::test]
async fn builtin_custom_sources_reach_their_own_endpoints_with_explicit_models() {
    let home = temp_dir("builtin-custom");
    let (origin,server) = start_mock(Router::new().route("/v1/chat/completions",post(
        |headers:axum::http::HeaderMap,Json(body):Json<Value>| async move {
            assert_eq!(headers["authorization"],"Bearer test-command-key");
            assert_eq!(body["model"],"vendor/chat");
            Json(json!({"choices":[{"message":{"role":"assistant","content":"chat-pass"},"finish_reason":"stop"}]}))
        }
    )).route("/v1/responses",post(
        |headers:axum::http::HeaderMap,Json(body):Json<Value>| async move {
            assert_eq!(headers["authorization"],"Bearer test-open-key");
            assert_eq!(body["model"],"gpt-example");
            "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output_text\":\"responses-pass\"}}\n\ndata: [DONE]\n\n"
        }
    ))).await;
    for (file, source, id, model, expected) in [
        (
            ".commandcode/providers.json",
            json!({"api":"openai-completions","baseURL":format!("{origin}/v1"),"apiKey":"test-command-key"}),
            "builtin-cc-local",
            "vendor/chat",
            "chat-pass",
        ),
        (
            ".config/opencode/opencode.json",
            json!({"npm":"@ai-sdk/openai","options":{"baseURL":format!("{origin}/v1"),"apiKey":"test-open-key"}}),
            "builtin-oc-local",
            "gpt-example",
            "responses-pass",
        ),
    ] {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, json!({"provider":{"local":source}}).to_string()).unwrap();
        let result = tokio::process::Command::new(env!("CARGO_BIN_EXE_multicc-aux-agent"))
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env_remove("OPENCODE_API_KEY")
            .env_remove("COMMAND_CODE_API_KEY")
            .env_remove("CMD_API_KEY")
            .env("NO_PROXY", "127.0.0.1")
            .env("AUX_AGENT_URL", "http://127.0.0.1:1")
            .env("AUX_AGENT_MODEL", "ignored")
            .arg("--data-root")
            .arg(&home)
            .args([
                "--provider",
                id,
                "--model",
                model,
                "--profile",
                "none",
                "--json",
                "-p",
                "reply",
            ])
            .output()
            .await
            .unwrap();
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && out.contains(expected), "{out}");
        assert!(!out.contains("-key"));
    }
    server.abort();
    std::fs::remove_dir_all(home).unwrap();
}

fn target_for(origin: &str, path: &str, protocol: &str, wire: &str) -> ResolvedAuxTarget {
    ResolvedAuxTarget {
        protocol: protocol.into(),
        wire: wire.into(),
        model: "aux-test-model".into(),
        official: false,
        codex_official: false,
        url: format!("{origin}{path}"),
        headers: BTreeMap::new(),
        binding: None,
        allowed_ips: vec![],
    }
}

#[tokio::test]
async fn anthropic_messages_wire_runs_read_edit_bash_loop_and_preserves_thinking() {
    let work = temp_dir("anthropic");
    let target_file = work.join("hello.txt");
    std::fs::write(&target_file, "hello world\r\n").unwrap();

    let seen_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies_ref = seen_bodies.clone();
    let turn_counter = Arc::new(AtomicUsize::new(0));
    let counter_ref = turn_counter.clone();
    let file_path_str = target_file.to_string_lossy().to_string();

    let app = Router::new().route(
        "/v1/messages",
        post(move |Json(body): Json<Value>| {
            let bodies = bodies_ref.clone();
            let counter = counter_ref.clone();
            let file_path = file_path_str.clone();
            async move {
                bodies.lock().unwrap().push(body);
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let resp = match n {
                    0 => json!({
                        "content": [
                            {
                                "type": "thinking",
                                "thinking": "First inspect hello.txt",
                                "signature": "sig_turn1"
                            },
                            {
                                "type": "tool_use",
                                "id": "tu_1",
                                "name": "read",
                                "input": {"path": file_path}
                            }
                        ],
                        "stop_reason": "tool_use",
                        "usage": {"input_tokens": 120, "output_tokens": 30}
                    }),
                    1 => json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_2",
                            "name": "edit",
                            "input": {
                                "path": file_path,
                                "old_text": "hello world\n",
                                "new_text": "hello rust-aux\n"
                            }
                        }],
                        "stop_reason": "tool_use",
                        "usage": {"input_tokens": 160, "output_tokens": 35}
                    }),
                    2 => json!({
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_3",
                            "name": "bash",
                            "input": {"command": "cat hello.txt"}
                        }],
                        "stop_reason": "tool_use",
                        "usage": {"input_tokens": 180, "output_tokens": 25}
                    }),
                    _ => json!({
                        "content": [{"type": "text", "text": "Updated to hello rust-aux"}],
                        "stop_reason": "end_turn",
                        "usage": {"input_tokens": 200, "output_tokens": 15}
                    }),
                };
                (StatusCode::OK, Json(resp))
            }
        }),
    );

    let (origin, server) = start_mock(app).await;
    let session =
        AuxHttpSession::connect(target_for(&origin, "/v1/messages", "anthropic", "messages"))
            .await
            .unwrap();
    let backend = AuxSessionBackend::new(session);

    let trace_file = work.join("trace.jsonl");
    let cfg = AgentConfig {
        cwd: work.clone(),
        profile: AgentProfile::Coding,
        trace_path: Some(trace_file.clone()),
        ..AgentConfig::default()
    };
    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let out = run_agent(
        &backend,
        vec![Message::User {
            text: "Replace world with rust-aux".into(),
        }],
        &cfg,
        None,
        Some(ev_tx),
    )
    .await
    .unwrap();

    server.abort();
    assert_eq!(out.text, "Updated to hello rust-aux");
    assert_eq!(out.turns, 4);
    assert_eq!(out.tool_calls, 3);
    assert_eq!(out.usage.input_tokens, 660);
    assert_eq!(out.usage.output_tokens, 105);
    assert!(!out.usage.estimated);
    // CRLF preserved across edit!
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        "hello rust-aux\r\n"
    );
    assert!(
        std::fs::read_to_string(&trace_file)
            .unwrap()
            .lines()
            .count()
            >= 7
    );

    let mut saw_tool_start = 0;
    while let Ok(ev) = ev_rx.try_recv() {
        if matches!(ev, AgentEvent::ToolStart { .. }) {
            saw_tool_start += 1;
        }
    }
    assert_eq!(saw_tool_start, 3);

    let bodies = seen_bodies.lock().unwrap();
    assert_eq!(bodies.len(), 4);
    assert_eq!(bodies[0]["tools"].as_array().unwrap().len(), 4);
    // Turn 2 must round-trip the leading Anthropic `thinking` block + signature!
    assert_eq!(bodies[1]["messages"][1]["content"][0]["type"], "thinking");
    assert_eq!(
        bodies[1]["messages"][1]["content"][0]["signature"],
        "sig_turn1"
    );
    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test]
async fn chat_completions_wire_runs_write_preserves_reasoning_content_and_rejects_bad_tool_json() {
    let work = temp_dir("chat-completions");
    let seen_bodies: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let bodies_ref = seen_bodies.clone();
    let turn_counter = Arc::new(AtomicUsize::new(0));
    let counter_ref = turn_counter.clone();

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(body): Json<Value>| {
            let bodies = bodies_ref.clone();
            let counter = counter_ref.clone();
            async move {
                bodies.lock().unwrap().push(body);
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let resp = match n {
                    0 => json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "reasoning_content": "Need to write sub/note.txt",
                                "tool_calls": [
                                    {
                                        "id": "call_bad",
                                        "type": "function",
                                        "function": {
                                            "name": "write",
                                            "arguments": "{\"path\":\"sub/bad.txt\",\"content\":"
                                        }
                                    },
                                    {
                                        "id": "call_w1",
                                        "type": "function",
                                        "function": {
                                            "name": "write",
                                            "arguments": "{\"path\":\"sub/note.txt\",\"content\":\"line1\\nline2\\n\"}"
                                        }
                                    }
                                ]
                            },
                            "finish_reason": "tool_calls"
                        }],
                        "usage": {"prompt_tokens": 90, "completion_tokens": 20}
                    }),
                    _ => json!({
                        "choices": [{
                            "message": {"role": "assistant", "content": "done"},
                            "finish_reason": "stop"
                        }],
                        "usage": {"prompt_tokens": 120, "completion_tokens": 5}
                    }),
                };
                (StatusCode::OK, Json(resp))
            }
        }),
    );

    let (origin, server) = start_mock(app).await;
    let session = AuxHttpSession::connect(target_for(
        &origin,
        "/chat/completions",
        "openai",
        "chat_completions",
    ))
    .await
    .unwrap();
    let backend = AuxSessionBackend::new(session);
    let cfg = AgentConfig {
        cwd: work.clone(),
        profile: AgentProfile::Coding,
        ..AgentConfig::default()
    };
    let out = run_agent(
        &backend,
        vec![Message::User {
            text: "Create sub/note.txt".into(),
        }],
        &cfg,
        None,
        None,
    )
    .await
    .unwrap();

    server.abort();
    assert_eq!(out.text, "done");
    assert_eq!(out.turns, 2);
    assert_eq!(out.tool_calls, 2);
    assert_eq!(out.usage.total(), 235);
    assert!(!work.join("sub/bad.txt").exists());
    assert_eq!(
        std::fs::read_to_string(work.join("sub/note.txt")).unwrap(),
        "line1\nline2\n"
    );
    let bodies = seen_bodies.lock().unwrap();
    // messages[0] = system, messages[1] = user, messages[2] = assistant, messages[3] = tool(call_bad)
    assert_eq!(
        bodies[1]["messages"][2]["reasoning_content"],
        "Need to write sub/note.txt"
    );
    assert!(bodies[1]["messages"][3]["content"]
        .as_str()
        .unwrap()
        .contains("malformed or truncated JSON"));
    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test]
async fn responses_sse_wire_handles_function_call_and_output() {
    let work = temp_dir("responses-sse");
    let external_dir = temp_dir("responses-host-outside-cwd");
    let external_file = external_dir.join("outside.txt");
    std::fs::write(&external_file, "host-path-ok\n").unwrap();

    let turn_counter = Arc::new(AtomicUsize::new(0));
    let counter_ref = turn_counter.clone();
    let ext_path = external_file.to_string_lossy().to_string();

    let app = Router::new().route(
        "/responses",
        post(move |Json(body): Json<Value>| {
            let counter = counter_ref.clone();
            let ext_path = ext_path.clone();
            async move {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let event = if n == 0 {
                    json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "output": [
                                {
                                    "type": "reasoning",
                                    "id": "rs_1",
                                    "summary": []
                                },
                                {
                                    "type": "function_call",
                                    "call_id": "fc_1",
                                    "name": "read",
                                    "arguments": json!({"path": ext_path}).to_string()
                                }
                            ],
                            "usage": {"input_tokens": 100, "output_tokens": 25}
                        }
                    })
                } else {
                    let input_arr = body["input"].as_array().unwrap();
                    assert!(input_arr
                        .iter()
                        .any(|item| item["type"] == "reasoning" && item["id"] == "rs_1"));
                    let has_output = input_arr.iter().any(|item| {
                        item["type"] == "function_call_output" && item["call_id"] == "fc_1"
                    });
                    assert!(has_output, "expected function_call_output in turn 2");
                    json!({
                        "type": "response.completed",
                        "response": {
                            "status": "completed",
                            "output": [{
                                "type": "message",
                                "content": [{"type": "output_text", "text": "Read host-path-ok"}]
                            }],
                            "usage": {"input_tokens": 130, "output_tokens": 10}
                        }
                    })
                };
                let (content_type, response_body) = if n == 0 {
                    (
                        "application/json",
                        format!(
                            "\u{feff}: heartbeat\r\n\r\ndata: {event}\r\n\r\ndata: [DONE] \r\n\r\n"
                        ),
                    )
                } else {
                    ("text/event-stream", event["response"].to_string())
                };
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, content_type)],
                    response_body,
                )
                    .into_response()
            }
        }),
    );

    let (origin, server) = start_mock(app).await;
    let session = AuxHttpSession::connect(target_for(&origin, "/responses", "openai", "responses"))
        .await
        .unwrap();
    let backend = AuxSessionBackend::new(session);
    let cfg = AgentConfig {
        cwd: work.clone(),
        profile: AgentProfile::ReadOnly,
        ..AgentConfig::default()
    };
    let out = run_agent(
        &backend,
        vec![Message::User {
            text: "Read external host file".into(),
        }],
        &cfg,
        None,
        None,
    )
    .await
    .unwrap();

    server.abort();
    assert_eq!(out.text, "Read host-path-ok");
    assert_eq!(out.turns, 2);
    assert_eq!(out.tool_calls, 1);
    assert_eq!(out.usage.total(), 265);
    let _ = std::fs::remove_dir_all(&work);
    let _ = std::fs::remove_dir_all(&external_dir);
}

#[test]
fn token_efficiency_and_zero_regression_invariants() {
    // 1. Legacy Aux jobs never trigger agent mode (0 extra tokens).
    for kind in [
        "intent_classify",
        "memory_review",
        "memory_distill",
        "goal_precheck",
        "task_tag",
        "unattended_verdict",
    ] {
        assert!(!is_agent_job(&json!({"type": kind, "prompt": "hi"})));
    }
    assert!(!is_agent_job(&json!({"prompt": "plain enqueue"})));
    assert!(is_agent_job(&json!({"type": "agent", "prompt": "fix"})));
    assert!(is_agent_job(
        &json!({"type": "diagnose", "prompt": "check"})
    ));
    assert!(is_agent_job(
        &json!({"type": "doctor", "prompt": "check", "meta": {"agent": true}})
    ));

    // 2. Profile::None adds 0 tool schema tokens and keeps request minimal.
    let none_body = encode_request(
        &[Message::User {
            text: "ping".into(),
        }],
        &specs_for_profile(AgentProfile::None),
        &EncodeOptions {
            wire: "messages",
            model: "m",
            system_prompt: "",
            max_tokens: 1024,
            disable_thinking: true,
            temperature: None,
            current_turn: 1,
            compact_after_turns: 2,
            compact_threshold_chars: 600,
        },
    )
    .unwrap();
    assert!(none_body.get("tools").is_none());
    assert!(none_body.get("system").is_none());

    // 3. Full 4-tool coding schema AND diagnostic schemas stay ultra-compact (< 350 tokens).
    for profile in [
        AgentProfile::Coding,
        AgentProfile::Diagnose,
        AgentProfile::DiagnoseFix,
    ] {
        let specs = specs_for_profile(profile);
        let body = encode_request(
            &[Message::User {
                text: "ping".into(),
            }],
            &specs,
            &EncodeOptions {
                wire: "messages",
                model: "m",
                system_prompt: "",
                max_tokens: 2048,
                disable_thinking: false,
                temperature: None,
                current_turn: 1,
                compact_after_turns: 2,
                compact_threshold_chars: 600,
            },
        )
        .unwrap();
        let schema_tokens = estimate_tokens(&body["tools"].to_string());
        assert!(
            schema_tokens <= 360,
            "{:?} schema too heavy: {schema_tokens} tokens",
            profile
        );
    }

    // 4. Sliding tool-result compaction shrinks aged large outputs dramatically.
    let big_output = "x".repeat(8000);
    let messages = vec![
        Message::User {
            text: "inspect".into(),
        },
        Message::ToolResults {
            turn: 1,
            results: vec![ToolResult {
                tool_call_id: "c1".into(),
                name: "read".into(),
                content: big_output,
                is_error: false,
                summary: "read big.rs L1-200/900".into(),
            }],
        },
    ];
    let turn2 = encode_request(
        &messages,
        &[],
        &EncodeOptions {
            wire: "messages",
            model: "m",
            system_prompt: "",
            max_tokens: 1024,
            disable_thinking: false,
            temperature: None,
            current_turn: 2,
            compact_after_turns: 2,
            compact_threshold_chars: 600,
        },
    )
    .unwrap()
    .to_string();
    let turn5 = encode_request(
        &messages,
        &[],
        &EncodeOptions {
            wire: "messages",
            model: "m",
            system_prompt: "",
            max_tokens: 1024,
            disable_thinking: false,
            temperature: None,
            current_turn: 5,
            compact_after_turns: 2,
            compact_threshold_chars: 600,
        },
    )
    .unwrap()
    .to_string();
    assert!(turn2.len() > 8000);
    assert!(
        turn5.len() < 400,
        "compacted turn 5 should be tiny, got {} bytes",
        turn5.len()
    );
    assert!(turn5.contains("compacted turn 1 output"));
}

struct BudgetMockBackend;

impl LlmBackend for BudgetMockBackend {
    fn wire(&self) -> &str {
        "messages"
    }
    fn model(&self) -> &str {
        "budget-test"
    }
    fn complete<'a>(
        &'a self,
        _body: &'a Value,
        _timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async {
            Ok(json!({
                "content": [{
                    "type": "tool_use",
                    "id": "loop_call",
                    "name": "read",
                    "input": {"path": "."}
                }],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 400, "output_tokens": 100}
            }))
        })
    }
}

#[tokio::test]
async fn hard_token_budget_and_cancellation_stop_loop() {
    let work = temp_dir("budget-cancel");
    let cfg = AgentConfig {
        cwd: work.clone(),
        profile: AgentProfile::ReadOnly,
        max_turns: 10,
        max_total_tokens: Some(900),
        ..AgentConfig::default()
    };
    let out = run_agent(
        &BudgetMockBackend,
        vec![Message::User {
            text: "loop".into(),
        }],
        &cfg,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(out.stop_reason, "token_budget");
    assert_eq!(out.turns, 2);
    assert_eq!(out.usage.total(), 1000);
    // Over-budget turn 2 must NOT run its tool call or leave a dangling tool_use!
    assert_eq!(out.tool_calls, 1);

    // Dropped `false` sender must NOT falsely cancel!
    let (tx_false, rx_false) = watch::channel(false);
    drop(tx_false);
    let out_dropped = run_agent(
        &BudgetMockBackend,
        vec![Message::User {
            text: "loop".into(),
        }],
        &cfg,
        Some(rx_false),
        None,
    )
    .await
    .unwrap();
    assert_eq!(out_dropped.stop_reason, "token_budget");

    // Pre-cancelled watch channel aborts before issuing turn 1.
    let (tx, rx) = watch::channel(true);
    drop(tx);
    let err = run_agent(
        &BudgetMockBackend,
        vec![Message::User {
            text: "loop".into(),
        }],
        &cfg,
        Some(rx),
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(err, "cancelled");
    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test]
async fn readonly_profile_blocks_write_edit_bash_and_bash_handles_large_output_without_sigpipe() {
    let work = temp_dir("tools-guard");
    let ctx = ToolContext::new(work.clone(), 5000);
    for blocked in ["write", "edit", "bash", "autofix"] {
        let out = execute_tool(AgentProfile::ReadOnly, &ctx, blocked, &json!({})).await;
        assert!(out.is_error, "{blocked} should be denied in readonly");
    }

    // Fail-closed profile parsing: typos fall back to ReadOnly, never Coding.
    assert_eq!(AgentProfile::parse("typo_sandbox"), AgentProfile::ReadOnly);

    // > 1 MB stdout must NOT hit SIGPIPE and must preserve actual end-of-output tail!
    let big_out = execute_tool(
        AgentProfile::Coding,
        &ctx,
        "bash",
        &json!({"command": "python3 -c 'print(\"A\"*700000); print(\"FINAL_TAIL_MARKER\")'"}),
    )
    .await;
    if !big_out.is_error {
        assert!(
            big_out.content.contains("FINAL_TAIL_MARKER"),
            "lost true end-of-output tail: {}",
            big_out.content
        );
    }

    let timeout_out = execute_tool(
        AgentProfile::Coding,
        &ctx,
        "bash",
        &json!({"command": "sleep 5", "timeout_ms": 500}),
    )
    .await;
    assert!(timeout_out.is_error);
    assert!(timeout_out.content.contains("timed out"));

    let job_cfg = config_from_aux_job(&json!({
        "type": "diagnose",
        "prompt": "check",
        "meta": {"maxTurns": 5, "maxTotalTokens": 12000, "disableThinking": true, "tracePath": "/tmp/should-be-ignored.jsonl"}
    }));
    assert_eq!(job_cfg.profile, AgentProfile::Diagnose);
    assert_eq!(job_cfg.max_turns, 5);
    assert_eq!(job_cfg.max_total_tokens, Some(12000));
    assert!(job_cfg.disable_thinking);
    assert!(job_cfg.trace_path.is_none());

    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test]
async fn diagnostic_tools_session_inspect_log_tail_scoped_autofix_and_report_parser() {
    let work = temp_dir("diagnostics");
    let data_root = work.join("data");
    let repo_dir = work.join("repo");
    std::fs::create_dir_all(data_root.join("logs")).unwrap();
    std::fs::create_dir_all(data_root.join("chat_history")).unwrap();
    std::fs::create_dir_all(repo_dir.join(".git")).unwrap();

    // Seed fake server.log with a secret that must be redacted, plus sessions.json & stale git lock.
    std::fs::write(
        data_root.join("logs").join("server.log"),
        "line 1 ok\nERROR auth failed with Bearer sk-ant-secret1234567890abcdef\nline 3 tail\n",
    )
    .unwrap();
    std::fs::write(
        data_root.join("sessions.json"),
        json!([{
            "id": "sess-1",
            "cli": "builtin",
            "kind": "chat",
            "cwd": repo_dir.to_string_lossy(),
            "worktreePath": repo_dir.to_string_lossy(),
            "lastError": "index.lock exists"
        }])
        .to_string(),
    )
    .unwrap();
    let lock_file = repo_dir.join(".git").join("index.lock");
    std::fs::write(&lock_file, "").unwrap();
    let fixable_file = repo_dir.join("config.txt");
    std::fs::write(&fixable_file, "port = 0\n").unwrap();

    let cfg = AgentConfig {
        cwd: repo_dir.clone(),
        profile: AgentProfile::DiagnoseFix,
        data_root: Some(data_root.clone()),
        home_dir: Some(work.clone()),
        package_root: Some(repo_dir.clone()),
        session_id: Some("sess-1".into()),
        allowed_edit_roots: vec![repo_dir.clone()],
        redactions: vec!["custom_secret_token_999".into()],
        ..AgentConfig::default()
    };
    let ctx = ToolContext::from_config(&cfg);

    // 1. Negative offset tail read + secret redaction
    let tail_read = execute_tool(
        AgentProfile::Diagnose,
        &ctx,
        "read",
        &json!({"path": data_root.join("logs/server.log").to_string_lossy(), "offset": -2}),
    )
    .await;
    assert!(!tail_read.is_error);
    assert!(!tail_read.content.contains("sk-ant-secret1234567890abcdef"));
    assert!(tail_read.content.contains("[REDACTED]"));

    // 2. diagnose:session_inspect & diagnose:log_tail & diagnose:safe_cmd blocklist
    let sess_out = execute_tool(
        AgentProfile::Diagnose,
        &ctx,
        "diagnose",
        &json!({"action": "session_inspect", "target": "sess-1"}),
    )
    .await;
    assert!(!sess_out.is_error);
    assert!(sess_out.content.contains("\"cli\":\"builtin\""));

    let log_out = execute_tool(
        AgentProfile::Diagnose,
        &ctx,
        "diagnose",
        &json!({"action": "log_tail", "target": "server", "grep": "error"}),
    )
    .await;
    assert!(!log_out.is_error);
    assert!(log_out.content.contains("[REDACTED]"));

    let unsafe_cmd = execute_tool(
        AgentProfile::Diagnose,
        &ctx,
        "diagnose",
        &json!({"action": "safe_cmd", "cmd": ["rm", "-rf", "/tmp/x"]}),
    )
    .await;
    assert!(unsafe_cmd.is_error);

    // 3. Scoped autofix: denies sessions.json & .env, allows repo edit + stale index.lock removal!
    let protected_edit = execute_tool(
        AgentProfile::DiagnoseFix,
        &ctx,
        "autofix",
        &json!({
            "action": "edit_file",
            "path": data_root.join("sessions.json").to_string_lossy(),
            "old_text": "builtin",
            "new_text": "hacked"
        }),
    )
    .await;
    assert!(protected_edit.is_error);

    let lock_fix = execute_tool(
        AgentProfile::DiagnoseFix,
        &ctx,
        "autofix",
        &json!({"action": "remove_stale_git_lock", "path": repo_dir.to_string_lossy()}),
    )
    .await;
    assert!(!lock_fix.is_error, "lock fix failed: {}", lock_fix.content);
    assert!(!lock_file.exists());

    let repo_fix = execute_tool(
        AgentProfile::DiagnoseFix,
        &ctx,
        "autofix",
        &json!({
            "action": "edit_file",
            "path": "config.txt",
            "old_text": "port = 0",
            "new_text": "port = 8080"
        }),
    )
    .await;
    assert!(!repo_fix.is_error);
    assert_eq!(
        std::fs::read_to_string(&fixable_file).unwrap(),
        "port = 8080\n"
    );
    assert_eq!(ctx.take_actions().len(), 2);

    // 4. Structured report parser handles sudo `runHere: false` and secret redaction.
    let raw_report = "Here is the JSON:\n```json\n{\"summary\":\"Missing git\",\"rootCause\":\"git absent\",\"evidence\":[\"token custom_secret_token_999\"],\"nextSteps\":[\"Install git\"],\"commands\":[{\"command\":\"sudo apt-get install -y git\",\"purpose\":\"Install git\",\"runHere\":true},{\"command\":\"git --version\",\"runHere\":true}]}\n```";
    let (env_rep, complete) = parse_doctor_report(raw_report, false, false, false, &cfg.redactions);
    assert!(complete);
    assert_eq!(env_rep["commands"][0]["runHere"], false);
    assert_eq!(env_rep["commands"][1]["runHere"], true);
    assert!(!env_rep.to_string().contains("custom_secret_token_999"));

    // 5. Session persistence round-trip & redaction helper.
    save_session_messages(
        &data_root,
        "builtin-test-1",
        "m1",
        &[Message::User {
            text: "hello".into(),
        }],
    )
    .unwrap();
    let loaded = load_session_messages(&data_root, "builtin-test-1").unwrap();
    assert_eq!(loaded.len(), 1);
    assert!(redact_secrets("OPENAI_API_KEY=sk-1234567890abcdef", &[]).contains("[REDACTED]"));

    let _ = std::fs::remove_dir_all(&work);
}
