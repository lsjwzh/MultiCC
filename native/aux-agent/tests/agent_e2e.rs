use axum::{
    http::{header, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use multicc_aux_agent::{
    config_from_aux_job, is_agent_job, run_agent,
    tools::{execute_tool, specs_for_profile, ToolContext},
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
async fn anthropic_messages_wire_runs_read_edit_bash_loop() {
    let work = temp_dir("anthropic");
    let target_file = work.join("hello.txt");
    std::fs::write(&target_file, "hello world\n").unwrap();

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
                        "content": [{
                            "type": "tool_use",
                            "id": "tu_1",
                            "name": "read",
                            "input": {"path": file_path}
                        }],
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
                                "old_text": "world",
                                "new_text": "rust-aux"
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
    assert_eq!(
        std::fs::read_to_string(&target_file).unwrap(),
        "hello rust-aux\n"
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
    let _ = std::fs::remove_dir_all(&work);
}

#[tokio::test]
async fn chat_completions_wire_runs_write_and_read() {
    let work = temp_dir("chat-completions");
    let turn_counter = Arc::new(AtomicUsize::new(0));
    let counter_ref = turn_counter.clone();

    let app = Router::new().route(
        "/chat/completions",
        post(move |Json(_body): Json<Value>| {
            let counter = counter_ref.clone();
            async move {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let resp = match n {
                    0 => json!({
                        "choices": [{
                            "message": {
                                "role": "assistant",
                                "content": null,
                                "tool_calls": [{
                                    "id": "call_w1",
                                    "type": "function",
                                    "function": {
                                        "name": "write",
                                        "arguments": "{\"path\":\"sub/note.txt\",\"content\":\"line1\\nline2\\n\"}"
                                    }
                                }]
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
    assert_eq!(out.tool_calls, 1);
    assert_eq!(out.usage.total(), 235);
    assert_eq!(
        std::fs::read_to_string(work.join("sub/note.txt")).unwrap(),
        "line1\nline2\n"
    );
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
                            "output": [{
                                "type": "function_call",
                                "call_id": "fc_1",
                                "name": "read",
                                "arguments": json!({"path": ext_path}).to_string()
                            }],
                            "usage": {"input_tokens": 100, "output_tokens": 25}
                        }
                    })
                } else {
                    let has_output = body["input"].as_array().unwrap().iter().any(|item| {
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
                let sse_body = format!("data: {event}\n\ndata: [DONE]\n\n");
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    sse_body,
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

    // 3. Full 4-tool schema stays ultra-compact (< 350 tokens total).
    let coding_specs = specs_for_profile(AgentProfile::Coding);
    let coding_body = encode_request(
        &[Message::User { text: "ping".into() }],
        &coding_specs,
        &EncodeOptions {
            wire: "messages",
            model: "m",
            system_prompt: "Local Aux agent. cwd: /tmp\nTools: read,write,edit,bash. Read before edit; prefer edit over write; keep commands and final reply concise.",
            max_tokens: 4096,
            disable_thinking: false,
            temperature: None,
            current_turn: 1,
            compact_after_turns: 2,
            compact_threshold_chars: 600,
        },
    )
    .unwrap();
    let schema_tokens = estimate_tokens(&coding_body["tools"].to_string());
    assert!(
        schema_tokens <= 350,
        "4-tool schema too heavy: {schema_tokens} tokens"
    );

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
async fn readonly_profile_blocks_write_edit_bash_and_bash_enforces_timeout() {
    let work = temp_dir("tools-guard");
    let ctx = ToolContext::new(work.clone(), 1000);
    for blocked in ["write", "edit", "bash"] {
        let out = execute_tool(AgentProfile::ReadOnly, &ctx, blocked, &json!({})).await;
        assert!(out.is_error, "{blocked} should be denied in readonly");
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
        "type": "agent",
        "prompt": "check",
        "meta": {"profile": "readonly", "maxTurns": 5, "maxTotalTokens": 12000, "disableThinking": true}
    }));
    assert_eq!(job_cfg.profile, AgentProfile::ReadOnly);
    assert_eq!(job_cfg.max_turns, 5);
    assert_eq!(job_cfg.max_total_tokens, Some(12000));
    assert!(job_cfg.disable_thinking);

    let _ = std::fs::remove_dir_all(&work);
}
