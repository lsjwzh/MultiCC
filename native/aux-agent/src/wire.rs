//! Three-wire request encoding and response decoding for Aux providers:
//! - `messages` (Anthropic Messages API)
//! - `chat_completions` (OpenAI-compatible Chat Completions API)
//! - `responses` (OpenAI Responses API & Codex Official)
//!
//! Includes sliding tool-result compaction and multi-turn reasoning/thinking
//! block preservation so tool loops work reliably across thinking models.
use crate::types::{
    estimate_tokens, Message, StopReason, ToolCall, ToolResult, ToolSpec, TurnResponse, Usage,
};
use serde_json::{json, Value};

pub struct EncodeOptions<'a> {
    pub wire: &'a str,
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub max_tokens: u64,
    pub disable_thinking: bool,
    pub temperature: Option<f64>,
    pub current_turn: usize,
    pub compact_after_turns: usize,
    pub compact_threshold_chars: usize,
}

fn effective_tool_content(
    res: &ToolResult,
    result_turn: usize,
    opts: &EncodeOptions<'_>,
) -> String {
    let cutoff = opts.current_turn.saturating_sub(opts.compact_after_turns);
    if result_turn < cutoff && res.content.len() > opts.compact_threshold_chars {
        format!(
            "[compacted turn {result_turn} output ({}B): {}]",
            res.content.len(),
            res.summary
        )
    } else {
        res.content.clone()
    }
}

pub fn encode_request(
    messages: &[Message],
    tools: &[ToolSpec],
    opts: &EncodeOptions<'_>,
) -> Result<Value, String> {
    match opts.wire {
        "messages" => Ok(encode_anthropic(messages, tools, opts)),
        "chat_completions" => Ok(encode_chat_completions(messages, tools, opts)),
        "responses" => Ok(encode_responses(messages, tools, opts)),
        other => Err(format!("不支持的 Aux wire API: {other}")),
    }
}

fn encode_anthropic(messages: &[Message], tools: &[ToolSpec], opts: &EncodeOptions<'_>) -> Value {
    let mut encoded = Vec::with_capacity(messages.len());
    for msg in messages {
        match msg {
            Message::User { text } => {
                encoded.push(json!({"role": "user", "content": text}));
            }
            Message::Assistant {
                text,
                tool_calls,
                reasoning,
            } => {
                let anthropic_thinking: Vec<Value> = reasoning
                    .iter()
                    .filter(|b| matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")))
                    .cloned()
                    .collect();
                if tool_calls.is_empty() && anthropic_thinking.is_empty() {
                    encoded.push(json!({"role": "assistant", "content": text}));
                } else {
                    let mut blocks =
                        Vec::with_capacity(anthropic_thinking.len() + tool_calls.len() + 1);
                    if !opts.disable_thinking {
                        blocks.extend(anthropic_thinking);
                    }
                    if !text.is_empty() {
                        blocks.push(json!({"type": "text", "text": text}));
                    }
                    for call in tool_calls {
                        blocks.push(json!({
                            "type": "tool_use",
                            "id": call.id,
                            "name": call.name,
                            "input": call.arguments,
                        }));
                    }
                    if blocks.is_empty() {
                        blocks.push(json!({"type": "text", "text": ""}));
                    }
                    encoded.push(json!({"role": "assistant", "content": blocks}));
                }
            }
            Message::ToolResults { turn, results } => {
                let blocks: Vec<Value> = results
                    .iter()
                    .map(|res| {
                        let content = effective_tool_content(res, *turn, opts);
                        let mut b = json!({
                            "type": "tool_result",
                            "tool_use_id": res.tool_call_id,
                            "content": content,
                        });
                        if res.is_error {
                            b["is_error"] = json!(true);
                        }
                        b
                    })
                    .collect();
                encoded.push(json!({"role": "user", "content": blocks}));
            }
        }
    }
    let mut body = json!({
        "model": opts.model,
        "max_tokens": opts.max_tokens,
        "messages": encoded,
    });
    if !opts.system_prompt.is_empty() {
        body["system"] = json!(opts.system_prompt);
    }
    if !tools.is_empty() {
        let specs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(specs);
    }
    if opts.disable_thinking {
        body["thinking"] = json!({"type": "disabled"});
    }
    if let Some(temp) = opts.temperature {
        body["temperature"] = json!(temp);
    }
    body
}

fn is_openai_reasoning_model(model: &str) -> bool {
    let lower = model.trim().to_ascii_lowercase();
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    tail.starts_with("o1")
        || tail.starts_with("o3")
        || tail.starts_with("o4")
        || tail.starts_with("gpt-5")
}

fn encode_chat_completions(
    messages: &[Message],
    tools: &[ToolSpec],
    opts: &EncodeOptions<'_>,
) -> Value {
    let mut encoded = Vec::with_capacity(messages.len() + 1);
    if !opts.system_prompt.is_empty() {
        encoded.push(json!({"role": "system", "content": opts.system_prompt}));
    }
    for msg in messages {
        match msg {
            Message::User { text } => {
                encoded.push(json!({"role": "user", "content": text}));
            }
            Message::Assistant {
                text,
                tool_calls,
                reasoning,
            } => {
                let reasoning_content = reasoning
                    .iter()
                    .find_map(|r| r["reasoning_content"].as_str())
                    .filter(|s| !s.is_empty());
                if tool_calls.is_empty() {
                    let mut m = json!({"role": "assistant", "content": text});
                    if let Some(rc) = reasoning_content {
                        m["reasoning_content"] = json!(rc);
                    }
                    encoded.push(m);
                } else {
                    let calls: Vec<Value> = tool_calls
                        .iter()
                        .map(|c| {
                            json!({
                                "id": c.id,
                                "type": "function",
                                "function": {
                                    "name": c.name,
                                    "arguments": c.arguments.to_string(),
                                }
                            })
                        })
                        .collect();
                    let content = if text.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    };
                    let mut m = json!({
                        "role": "assistant",
                        "content": content,
                        "tool_calls": calls,
                    });
                    if let Some(rc) = reasoning_content {
                        m["reasoning_content"] = json!(rc);
                    }
                    encoded.push(m);
                }
            }
            Message::ToolResults { turn, results } => {
                for res in results {
                    encoded.push(json!({
                        "role": "tool",
                        "tool_call_id": res.tool_call_id,
                        "content": effective_tool_content(res, *turn, opts),
                    }));
                }
            }
        }
    }
    let mut body = json!({
        "model": opts.model,
        "messages": encoded,
    });
    if is_openai_reasoning_model(opts.model) {
        body["max_completion_tokens"] = json!(opts.max_tokens);
    } else {
        body["max_tokens"] = json!(opts.max_tokens);
    }
    if !tools.is_empty() {
        let specs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
        body["tools"] = Value::Array(specs);
    }
    if let Some(temp) = opts.temperature {
        if !is_openai_reasoning_model(opts.model) {
            body["temperature"] = json!(temp);
        }
    }
    body
}

fn encode_responses(messages: &[Message], tools: &[ToolSpec], opts: &EncodeOptions<'_>) -> Value {
    let mut input = Vec::with_capacity(messages.len());
    for msg in messages {
        match msg {
            Message::User { text } => {
                input.push(json!({
                    "role": "user",
                    "content": [{"type": "input_text", "text": text}],
                }));
            }
            Message::Assistant {
                text,
                tool_calls,
                reasoning,
            } => {
                for item in reasoning {
                    if item["type"].as_str() == Some("reasoning") {
                        input.push(item.clone());
                    }
                }
                if !text.is_empty() {
                    input.push(json!({
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": text}],
                    }));
                }
                for c in tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": c.id,
                        "name": c.name,
                        "arguments": c.arguments.to_string(),
                    }));
                }
            }
            Message::ToolResults { turn, results } => {
                for res in results {
                    input.push(json!({
                        "type": "function_call_output",
                        "call_id": res.tool_call_id,
                        "output": effective_tool_content(res, *turn, opts),
                    }));
                }
            }
        }
    }
    let mut body = json!({
        "model": opts.model,
        "input": input,
        "instructions": opts.system_prompt,
        "stream": true,
    });
    if !tools.is_empty() {
        let specs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                })
            })
            .collect();
        body["tools"] = Value::Array(specs);
    }
    body
}

fn text_field(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn parse_arguments_checked(raw: &Value) -> (Value, Option<String>) {
    if raw.is_object() {
        return (raw.clone(), None);
    }
    if raw.is_null() {
        return (json!({}), None);
    }
    if let Some(s) = raw.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return (json!({}), None);
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(parsed) if parsed.is_object() => return (parsed, None),
            Ok(_) => {
                return (
                    json!({}),
                    Some("tool arguments must be a JSON object".into()),
                )
            }
            Err(err) => {
                return (
                    json!({}),
                    Some(format!(
                        "malformed or truncated JSON tool arguments: {err}"
                    )),
                )
            }
        }
    }
    (
        json!({}),
        Some("tool arguments must be a JSON object".into()),
    )
}

fn decode_usage(
    wire: &str,
    v: &Value,
    request_payload: &str,
    output_text: &str,
    tool_calls: &[ToolCall],
) -> Usage {
    let u = &v["usage"];
    if u.is_object() {
        let (input, output, cache_read, cache_creation) = match wire {
            "messages" => (
                u["input_tokens"].as_u64().unwrap_or(0),
                u["output_tokens"].as_u64().unwrap_or(0),
                u["cache_read_input_tokens"].as_u64().unwrap_or(0),
                u["cache_creation_input_tokens"].as_u64().unwrap_or(0),
            ),
            "responses" => (
                u["input_tokens"].as_u64().unwrap_or(0),
                u["output_tokens"].as_u64().unwrap_or(0),
                u["input_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .unwrap_or(0),
                0,
            ),
            _ => (
                u["prompt_tokens"].as_u64().unwrap_or(0),
                u["completion_tokens"].as_u64().unwrap_or(0),
                u["prompt_tokens_details"]["cached_tokens"]
                    .as_u64()
                    .unwrap_or(0),
                0,
            ),
        };
        if input > 0 || output > 0 || cache_read > 0 || cache_creation > 0 {
            return Usage {
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cache_read,
                cache_creation_tokens: cache_creation,
                estimated: false,
            };
        }
    }
    let tool_out: String = tool_calls
        .iter()
        .map(|c| format!("{}{}", c.name, c.arguments))
        .collect();
    Usage {
        input_tokens: estimate_tokens(request_payload),
        output_tokens: estimate_tokens(output_text) + estimate_tokens(&tool_out),
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        estimated: true,
    }
}

pub fn decode_response(
    wire: &str,
    v: &Value,
    request_payload: &str,
) -> Result<TurnResponse, String> {
    decode_response_for_turn(wire, v, request_payload, 0)
}

pub fn decode_response_for_turn(
    wire: &str,
    v: &Value,
    request_payload: &str,
    turn: usize,
) -> Result<TurnResponse, String> {
    let mut texts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut reasoning = Vec::new();
    let stop_reason = match wire {
        "messages" => {
            let truncated = text_field(&v["stop_reason"]) == "max_tokens";
            if let Some(blocks) = v["content"].as_array() {
                for (idx, block) in blocks.iter().enumerate() {
                    match text_field(&block["type"]) {
                        "thinking" | "redacted_thinking" => {
                            reasoning.push(block.clone());
                        }
                        "text" => {
                            let t = text_field(&block["text"]);
                            if !t.is_empty() {
                                texts.push(t.to_string());
                            }
                        }
                        "tool_use" => {
                            let id = text_field(&block["id"]);
                            let name = text_field(&block["name"]);
                            if !name.is_empty() {
                                let (mut arguments, mut parse_error) =
                                    parse_arguments_checked(&block["input"]);
                                if truncated
                                    && parse_error.is_none()
                                    && idx + 1 == blocks.len()
                                    && arguments
                                        .as_object()
                                        .is_some_and(|m| m.is_empty())
                                {
                                    // Guard against max_tokens truncating a tool_use input into `{}`.
                                    parse_error = Some(
                                        "tool call truncated by max_tokens before arguments completed"
                                            .into(),
                                    );
                                    arguments = json!({});
                                }
                                tool_calls.push(ToolCall {
                                    id: if id.is_empty() {
                                        format!("call_t{turn}_{idx}")
                                    } else {
                                        id.to_string()
                                    },
                                    name: name.to_string(),
                                    arguments,
                                    parse_error,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            match text_field(&v["stop_reason"]) {
                "tool_use" => StopReason::ToolUse,
                "max_tokens" => {
                    if !tool_calls.is_empty() {
                        StopReason::ToolUse
                    } else {
                        StopReason::MaxTokens
                    }
                }
                "end_turn" | "" => {
                    if !tool_calls.is_empty() {
                        StopReason::ToolUse
                    } else {
                        StopReason::EndTurn
                    }
                }
                other => StopReason::Other(other.to_string()),
            }
        }
        "responses" => {
            if let Some(out) = v["output"].as_array() {
                for (idx, item) in out.iter().enumerate() {
                    match text_field(&item["type"]) {
                        "reasoning" => {
                            reasoning.push(item.clone());
                        }
                        "function_call" => {
                            let id = text_field(&item["call_id"]);
                            let fallback_id = text_field(&item["id"]);
                            let name = text_field(&item["name"]);
                            if !name.is_empty() {
                                let resolved_id = if !id.is_empty() {
                                    id.to_string()
                                } else if !fallback_id.is_empty() {
                                    fallback_id.to_string()
                                } else {
                                    format!("call_t{turn}_{idx}")
                                };
                                let (arguments, parse_error) =
                                    parse_arguments_checked(&item["arguments"]);
                                tool_calls.push(ToolCall {
                                    id: resolved_id,
                                    name: name.to_string(),
                                    arguments,
                                    parse_error,
                                });
                            }
                        }
                        _ => {
                            if let Some(content) = item["content"].as_array() {
                                for b in content {
                                    if matches!(b["type"].as_str(), Some("text" | "output_text")) {
                                        let t = text_field(&b["text"]);
                                        if !t.is_empty() {
                                            texts.push(t.to_string());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if texts.is_empty() {
                if let Some(ot) = v["output_text"].as_str().filter(|s| !s.is_empty()) {
                    texts.push(ot.to_string());
                }
            }
            if !tool_calls.is_empty() {
                StopReason::ToolUse
            } else {
                match text_field(&v["status"]) {
                    "incomplete" => StopReason::MaxTokens,
                    "completed" | "" => StopReason::EndTurn,
                    other => StopReason::Other(other.to_string()),
                }
            }
        }
        "chat_completions" => {
            let choice = &v["choices"][0];
            let msg = &choice["message"];
            if let Some(rc) = msg["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
                reasoning.push(json!({"reasoning_content": rc}));
            }
            if let Some(s) = msg["content"].as_str().filter(|s| !s.is_empty()) {
                texts.push(s.to_string());
            } else if let Some(arr) = msg["content"].as_array() {
                for b in arr {
                    let t = text_field(&b["text"]);
                    if !t.is_empty() {
                        texts.push(t.to_string());
                    }
                }
            }
            if let Some(calls) = msg["tool_calls"].as_array() {
                for (idx, call) in calls.iter().enumerate() {
                    let id = text_field(&call["id"]);
                    let name = text_field(&call["function"]["name"]);
                    if !name.is_empty() {
                        let (arguments, parse_error) =
                            parse_arguments_checked(&call["function"]["arguments"]);
                        tool_calls.push(ToolCall {
                            id: if id.is_empty() {
                                format!("call_t{turn}_{idx}")
                            } else {
                                id.to_string()
                            },
                            name: name.to_string(),
                            arguments,
                            parse_error,
                        });
                    }
                }
            }
            if !tool_calls.is_empty() {
                StopReason::ToolUse
            } else {
                match text_field(&choice["finish_reason"]) {
                    "tool_calls" => StopReason::ToolUse,
                    "length" => StopReason::MaxTokens,
                    "stop" | "" => StopReason::EndTurn,
                    other => StopReason::Other(other.to_string()),
                }
            }
        }
        other => return Err(format!("不支持的 Aux wire API: {other}")),
    };

    let text = texts.join("\n");
    if text.trim().is_empty() && tool_calls.is_empty() {
        if stop_reason == StopReason::MaxTokens {
            return Err("Aux response truncated at max_tokens before emitting text".into());
        }
        return Err("Aux response contained no text or tool calls".into());
    }
    let usage = decode_usage(wire, v, request_payload, &text, &tool_calls);
    Ok(TurnResponse {
        text,
        tool_calls,
        reasoning,
        stop_reason,
        usage,
    })
}
