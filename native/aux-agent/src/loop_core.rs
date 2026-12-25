//! Core `pi`-style Agent Loop with strict token budgeting, sliding compaction,
//! cancellation support, and direct `aux_transport` integration.
use crate::{
    prompt::build_system_prompt,
    session::append_jsonl,
    tools::{execute_tool, specs_for_profile, summarize_call, ToolContext},
    types::{
        AgentConfig, AgentEvent, AgentOutput, AgentProfile, Message, ToolResult, Usage,
        DEFAULT_MAX_TOKENS_PER_TURN, DEFAULT_MAX_TOTAL_TOKENS, DEFAULT_MAX_TURNS,
        MAX_ALLOWED_TURNS,
    },
    wire::{decode_response, encode_request, EncodeOptions},
};
use multicc_cli_relay::aux_transport::AuxHttpSession;
use serde_json::{json, Value};
use std::{future::Future, path::PathBuf, pin::Pin, time::Instant};
use tokio::sync::{mpsc, watch};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Minimal LLM backend abstraction so production runs use `AuxHttpSession`
/// while tests can inject deterministic mock backends for all three wires.
pub trait LlmBackend: Send + Sync {
    fn wire(&self) -> &str;
    fn model(&self) -> &str;
    fn complete<'a>(
        &'a self,
        body: &'a Value,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Value, String>>;
}

pub struct AuxSessionBackend {
    session: AuxHttpSession,
}

impl AuxSessionBackend {
    pub fn new(session: AuxHttpSession) -> Self {
        Self { session }
    }

    pub fn session(&self) -> &AuxHttpSession {
        &self.session
    }
}

impl LlmBackend for AuxSessionBackend {
    fn wire(&self) -> &str {
        &self.session.target().wire
    }

    fn model(&self) -> &str {
        &self.session.target().model
    }

    fn complete<'a>(
        &'a self,
        body: &'a Value,
        timeout_ms: u64,
    ) -> BoxFuture<'a, Result<Value, String>> {
        Box::pin(async move { self.session.post_json(body, timeout_ms).await })
    }
}

fn emit(tx: &Option<mpsc::UnboundedSender<AgentEvent>>, event: AgentEvent) {
    if let Some(sender) = tx {
        let _ = sender.send(event);
    }
}

fn trace(cfg: &AgentConfig, entry: Value) {
    if let Some(path) = cfg.trace_path.as_deref() {
        let _ = append_jsonl(path, &entry);
    }
}

fn is_cancelled(cancel: &Option<watch::Receiver<bool>>) -> bool {
    cancel.as_ref().is_some_and(|rx| *rx.borrow())
}

/// Executes a bounded multi-turn agent loop over `messages`.
pub async fn run_agent(
    backend: &dyn LlmBackend,
    mut messages: Vec<Message>,
    cfg: &AgentConfig,
    mut cancel: Option<watch::Receiver<bool>>,
    events: Option<mpsc::UnboundedSender<AgentEvent>>,
) -> Result<AgentOutput, String> {
    if messages.is_empty() {
        return Err("prompt required".into());
    }
    let tools = specs_for_profile(cfg.profile);
    let system_prompt = build_system_prompt(cfg.system_prompt.as_deref(), &cfg.cwd, &tools);
    let tool_ctx = ToolContext::new(cfg.cwd.clone(), cfg.command_timeout_ms);
    let max_turns = cfg.max_turns.clamp(1, MAX_ALLOWED_TURNS);
    let max_tokens = cfg.max_tokens_per_turn.clamp(128, 32_768);

    let mut cumulative = Usage::default();
    let mut total_tool_calls = 0usize;
    let mut last_text = String::new();
    let mut last_summaries: Vec<String> = Vec::new();
    let mut final_stop = String::from("end_turn");
    let mut turns_done = 0usize;

    for turn in 1..=max_turns {
        if is_cancelled(&cancel) {
            return Err("cancelled".into());
        }
        if turn > 1 {
            if let Some(budget) = cfg.max_total_tokens {
                if cumulative.total() >= budget {
                    final_stop = "token_budget".into();
                    break;
                }
            }
        }

        turns_done = turn;
        emit(&events, AgentEvent::TurnStart { turn });

        let req_body = encode_request(
            &messages,
            &tools,
            &EncodeOptions {
                wire: backend.wire(),
                model: backend.model(),
                system_prompt: &system_prompt,
                max_tokens,
                disable_thinking: cfg.disable_thinking,
                temperature: cfg.temperature,
                current_turn: turn,
                compact_after_turns: cfg.compact_after_turns,
                compact_threshold_chars: cfg.compact_threshold_chars,
            },
        )?;
        let req_serialized = req_body.to_string();

        let raw_response = if let Some(ref mut rx) = cancel {
            tokio::select! {
                biased;
                changed = rx.changed() => {
                    if changed.is_err() || *rx.borrow() {
                        return Err("cancelled".into());
                    }
                    backend.complete(&req_body, cfg.turn_timeout_ms).await?
                }
                res = backend.complete(&req_body, cfg.turn_timeout_ms) => res?,
            }
        } else {
            backend.complete(&req_body, cfg.turn_timeout_ms).await?
        };

        let parsed = decode_response(backend.wire(), &raw_response, &req_serialized)?;
        cumulative.add(&parsed.usage);
        if !parsed.text.trim().is_empty() {
            last_text = parsed.text.clone();
        }
        emit(
            &events,
            AgentEvent::TurnEnd {
                turn,
                usage: parsed.usage,
                cumulative,
            },
        );
        trace(
            cfg,
            json!({
                "event": "turn",
                "turn": turn,
                "stopReason": parsed.stop_reason.as_str(),
                "toolCalls": parsed.tool_calls.len(),
                "usage": parsed.usage.to_json(),
            }),
        );

        messages.push(Message::Assistant {
            text: parsed.text.clone(),
            tool_calls: parsed.tool_calls.clone(),
        });

        if parsed.tool_calls.is_empty() {
            final_stop = parsed.stop_reason.as_str().to_string();
            break;
        }

        let mut results = Vec::with_capacity(parsed.tool_calls.len());
        for call in &parsed.tool_calls {
            if is_cancelled(&cancel) {
                return Err("cancelled".into());
            }
            total_tool_calls += 1;
            let call_summary = summarize_call(&call.name, &call.arguments);
            emit(
                &events,
                AgentEvent::ToolStart {
                    turn,
                    id: call.id.clone(),
                    name: call.name.clone(),
                    summary: call_summary.clone(),
                },
            );
            let started = Instant::now();
            let output = if let Some(ref mut rx) = cancel {
                tokio::select! {
                    biased;
                    changed = rx.changed() => {
                        if changed.is_err() || *rx.borrow() {
                            return Err("cancelled".into());
                        }
                        execute_tool(cfg.profile, &tool_ctx, &call.name, &call.arguments).await
                    }
                    out = execute_tool(cfg.profile, &tool_ctx, &call.name, &call.arguments) => out,
                }
            } else {
                execute_tool(cfg.profile, &tool_ctx, &call.name, &call.arguments).await
            };
            let duration_ms = started.elapsed().as_millis() as u64;
            emit(
                &events,
                AgentEvent::ToolEnd {
                    turn,
                    id: call.id.clone(),
                    name: call.name.clone(),
                    is_error: output.is_error,
                    chars: output.content.len(),
                    duration_ms,
                },
            );
            trace(
                cfg,
                json!({
                    "event": "tool",
                    "turn": turn,
                    "id": call.id,
                    "name": call.name,
                    "isError": output.is_error,
                    "summary": output.summary,
                    "durationMs": duration_ms,
                }),
            );
            last_summaries.push(output.summary.clone());
            results.push(ToolResult {
                tool_call_id: call.id.clone(),
                name: call.name.clone(),
                content: output.content,
                is_error: output.is_error,
                summary: output.summary,
            });
        }
        messages.push(Message::ToolResults { turn, results });

        if turn == max_turns {
            final_stop = "max_turns".into();
        }
    }

    let final_text = if !last_text.trim().is_empty() {
        last_text
    } else if !last_summaries.is_empty() {
        format!(
            "[stopped: {final_stop}] Completed {} tool step(s): {}",
            total_tool_calls,
            last_summaries.join("; ")
        )
    } else {
        format!("[stopped: {final_stop}]")
    };

    emit(
        &events,
        AgentEvent::Finished {
            turns: turns_done,
            tool_calls: total_tool_calls,
            stop_reason: final_stop.clone(),
            usage: cumulative,
        },
    );

    Ok(AgentOutput {
        text: final_text,
        turns: turns_done,
        tool_calls: total_tool_calls,
        stop_reason: final_stop,
        usage: cumulative,
        messages,
    })
}

/// Returns `true` when an Aux queue job explicitly opts into multi-turn agent execution.
/// All legacy single-turn Aux jobs (`intent_classify`, `memory_review`, `goal_precheck`,
/// default enqueue, etc.) return `false` so their token usage has zero regression.
pub fn is_agent_job(job: &Value) -> bool {
    job["type"].as_str() == Some("agent")
        || job["meta"]["agent"] == true
        || job["meta"]["agent"].is_object()
}

/// Builds an `AgentConfig` from an Aux queue job payload (`job["meta"]` + `job["meta"]["agent"]`).
pub fn config_from_aux_job(job: &Value) -> AgentConfig {
    let meta = &job["meta"];
    let agent_meta = if meta["agent"].is_object() {
        &meta["agent"]
    } else {
        meta
    };
    let pick = |key: &str| {
        agent_meta
            .get(key)
            .filter(|v| !v.is_null())
            .or_else(|| meta.get(key).filter(|v| !v.is_null()))
    };
    let cwd = pick("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            crate::tools::resolve_host_path(
                &std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
                raw,
            )
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let profile = pick("profile")
        .and_then(Value::as_str)
        .map(AgentProfile::parse)
        .unwrap_or(AgentProfile::Coding);
    let system_prompt = job["systemPrompt"]
        .as_str()
        .or_else(|| pick("systemPrompt").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let max_turns = pick("maxTurns")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_ALLOWED_TURNS))
        .unwrap_or(DEFAULT_MAX_TURNS);
    let max_tokens_per_turn = pick("maxTokens")
        .and_then(Value::as_u64)
        .map(|n| n.clamp(128, 32_768))
        .unwrap_or(DEFAULT_MAX_TOKENS_PER_TURN);
    let max_total_tokens = match pick("maxTotalTokens") {
        Some(v) if v.as_u64() == Some(0) => None,
        Some(v) => v
            .as_u64()
            .map(|n| n.max(256))
            .or(Some(DEFAULT_MAX_TOTAL_TOKENS)),
        None => Some(DEFAULT_MAX_TOTAL_TOKENS),
    };
    let turn_timeout_ms = pick("timeout")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::env::var("AUX_TIMEOUT_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(90_000)
                .max(10_000)
        });
    let command_timeout_ms = pick("commandTimeoutMs")
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .unwrap_or(30_000)
        .clamp(500, 120_000);
    let disable_thinking = pick("disableThinking")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let temperature = pick("temperature")
        .and_then(Value::as_f64)
        .filter(|t| t.is_finite() && (0.0..=2.0).contains(t));
    let trace_path = pick("tracePath")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| crate::tools::resolve_host_path(&cwd, s));

    AgentConfig {
        cwd,
        profile,
        system_prompt,
        max_turns,
        max_tokens_per_turn,
        max_total_tokens,
        turn_timeout_ms,
        command_timeout_ms,
        disable_thinking,
        temperature,
        trace_path,
        ..AgentConfig::default()
    }
}

/// Formal gateway entry point: runs an Aux job via `AuxHttpSession` and returns
/// `(transport_meta_json, Result<answer_text, error_text>)` matching `aux_transport::execute`.
pub async fn run_aux_job(
    root: PathBuf,
    home: PathBuf,
    job: Value,
    cancel: Option<watch::Receiver<bool>>,
    events: Option<mpsc::UnboundedSender<AgentEvent>>,
) -> (Value, Result<String, String>) {
    let prompt = job["prompt"].as_str().unwrap_or("").trim().to_string();
    if prompt.is_empty() {
        return (Value::Null, Err("prompt required".into()));
    }
    let session = match AuxHttpSession::connect_from_config(root, home).await {
        Ok(s) => s,
        Err(e) => return (Value::Null, Err(e)),
    };
    let mut meta = session.target().meta_json();
    let cfg = config_from_aux_job(&job);
    let backend = AuxSessionBackend::new(session);
    let outcome = run_agent(
        &backend,
        vec![Message::User { text: prompt }],
        &cfg,
        cancel,
        events,
    )
    .await;
    match outcome {
        Ok(out) => {
            meta["agent"] = json!({
                "profile": cfg.profile.as_str(),
                "turns": out.turns,
                "toolCalls": out.tool_calls,
                "stopReason": out.stop_reason,
                "usage": out.usage.to_json(),
            });
            (meta, Ok(out.text))
        }
        Err(err) => {
            meta["agent"] = json!({
                "profile": cfg.profile.as_str(),
                "error": err,
            });
            (meta, Err(err))
        }
    }
}
