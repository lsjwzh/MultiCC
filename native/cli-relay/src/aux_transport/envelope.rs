use super::{message, text};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn decode_wire_envelope(wire: &str, sse: bool, data: &str) -> Result<Value, String> {
    let data = data.trim_start_matches(['\u{feff}', ' ', '\t', '\n', '\r']);
    if data.is_empty() {
        return Err(format!("Aux {wire} 上游返回空响应"));
    }
    if data.starts_with('<') {
        return Err(format!(
            "Provider configuration invalid: {wire} 上游返回网页，请检查线路 API 地址、路径和协议"
        ));
    }
    let stream = !data.starts_with(['{', '['])
        && (sse
            || ["data:", "event:", "id:", "retry:", ":"]
                .iter()
                .any(|prefix| data.starts_with(prefix)));
    let envelope = if stream {
        decode_stream(wire, data)?
    } else {
        serde_json::from_str(data).map_err(|error| {
            format!(
                "Aux {wire} 响应 JSON 无效（第 {} 行，第 {} 列）",
                error.line(),
                error.column()
            )
        })?
    };
    if !envelope["error"].is_null() || envelope["status"] == "failed" {
        return Err(message(&envelope, "Aux response failed"));
    }
    if wire == "responses"
        && (envelope["status"]
            .as_str()
            .is_some_and(|status| status != "completed")
            || envelope["output"].as_array().is_some_and(|items| {
                items.iter().any(|item| {
                    item["type"] == "function_call"
                        && (envelope["status"] != "completed"
                            || item
                                .get("status")
                                .is_some_and(|status| status != "completed"))
                })
            }))
    {
        return Err("Aux response incomplete".into());
    }
    if wire == "chat_completions" {
        let choice = &envelope["choices"][0];
        if choice["message"]["tool_calls"]
            .as_array()
            .is_some_and(|calls| !calls.is_empty())
            && !matches!(
                choice["finish_reason"].as_str(),
                Some("tool_calls" | "stop")
            )
        {
            return Err("Aux tool call incomplete".into());
        }
    }
    if wire == "messages"
        && envelope["stop_reason"] != "tool_use"
        && envelope["content"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_use"))
    {
        return Err("Aux tool call incomplete".into());
    }
    Ok(envelope)
}

fn decode_stream(wire: &str, data: &str) -> Result<Value, String> {
    if !matches!(wire, "responses" | "chat_completions") {
        return Err(format!("Aux {wire} 收到不支持的流式响应，请检查线路协议"));
    }
    let mut chat = ChatStream::default();
    let mut completed = None;
    let mut items = Vec::new();
    let mut streamed_text = String::new();
    let mut done = false;
    let mut payload = String::new();
    let mut event = "";
    for line in data.lines().chain([""]) {
        if let Some(value) = line.strip_prefix("data:") {
            payload.push_str(value.trim_start_matches([' ', '\t', '\u{feff}']));
            payload.push('\n');
        } else if let Some(kind) = line.strip_prefix("event:") {
            event = kind.trim();
        } else if line.trim().is_empty() {
            let kind = std::mem::take(&mut event);
            let raw = std::mem::take(&mut payload);
            match raw.trim() {
                "" | "ping" | "keep-alive" | "pong" => continue,
                "[DONE]" => {
                    done = true;
                    break;
                }
                _ => {}
            }
            let mut frame: Value = serde_json::from_str(&raw)
                .map_err(|_| format!("Aux {wire} 流式响应包含无效 JSON 帧"))?;
            let kind = frame["type"].as_str().unwrap_or(kind);
            if matches!(kind, "error" | "response.failed") || !frame["error"].is_null() {
                let error = if frame["response"]["error"].is_object() {
                    &frame["response"]
                } else {
                    &frame
                };
                return Err(message(error, "Aux stream failed"));
            }
            if wire == "chat_completions" {
                chat.push(&frame)?;
                continue;
            }
            match kind {
                "response.incomplete" | "response.cancelled" => {
                    return Err("Aux response incomplete".into())
                }
                "response.completed" if frame["response"].is_object() => {
                    if frame["response"].get("status").is_none() {
                        frame["response"]["status"] = json!("completed");
                    }
                    completed = Some(frame["response"].take());
                }
                "response.output_item.done" if frame["item"].is_object() => {
                    items.push(frame["item"].take())
                }
                "response.output_text.delta" => streamed_text.push_str(text(&frame["delta"])),
                _ => {}
            }
        }
    }
    if wire == "chat_completions" {
        return chat.finish(done);
    }
    let mut envelope = match completed {
        Some(response) => response,
        None if done
            && (!items.is_empty() || !streamed_text.is_empty())
            && !items.iter().any(|item| item["type"] == "function_call") =>
        {
            json!({"status":"completed"})
        }
        None => return Err("Aux Responses stream disconnected before completion".into()),
    };
    if envelope["output"].as_array().is_none_or(Vec::is_empty) && !items.is_empty() {
        envelope["output"] = Value::Array(items);
    }
    if text(&envelope["output_text"]).is_empty() && !streamed_text.is_empty() {
        envelope["output_text"] = Value::String(streamed_text);
    }
    Ok(envelope)
}

#[derive(Default)]
struct ChatStream {
    content: String,
    reasoning: String,
    calls: BTreeMap<u64, ToolCall>,
    usage: Value,
    finish_reason: Option<String>,
}

#[derive(Default)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
}

impl ChatStream {
    fn push(&mut self, frame: &Value) -> Result<(), String> {
        if frame["usage"].is_object() {
            self.usage = frame["usage"].clone();
        }
        let Some(choice) = frame["choices"].as_array().and_then(|choices| {
            choices
                .iter()
                .find(|item| item["index"].as_u64().unwrap_or(0) == 0)
        }) else {
            return Ok(());
        };
        if self.finish_reason.is_some() {
            return Err("Aux Chat stream continued after finish".into());
        }
        self.finish_reason = choice["finish_reason"].as_str().map(str::to_owned);
        let delta = &choice["delta"];
        self.content.push_str(text(&delta["content"]));
        self.reasoning.push_str(text(&delta["reasoning_content"]));
        for part in delta["tool_calls"].as_array().into_iter().flatten() {
            let index = part["index"]
                .as_u64()
                .ok_or("Aux tool call missing index")?;
            let call = self.calls.entry(index).or_default();
            if let Some(id) = part["id"].as_str().filter(|id| !id.is_empty()) {
                if !call.id.is_empty() && call.id != id {
                    return Err("Aux tool call index conflict".into());
                }
                call.id = id.to_owned();
            }
            call.name.push_str(text(&part["function"]["name"]));
            call.arguments
                .push_str(text(&part["function"]["arguments"]));
        }
        Ok(())
    }

    fn finish(self, done: bool) -> Result<Value, String> {
        if self.finish_reason.is_none() && (!done || !self.calls.is_empty()) {
            return Err("Aux Chat stream disconnected before completion".into());
        }
        let mut msg = json!({"role":"assistant","content":self.content});
        if !self.reasoning.is_empty() {
            msg["reasoning_content"] = self.reasoning.into();
        }
        if !self.calls.is_empty() {
            let mut calls = Vec::new();
            for call in self.calls.into_values() {
                if call.name.is_empty() || call.arguments.trim().is_empty() {
                    return Err("Aux tool call incomplete".into());
                }
                calls.push(json!({"id":call.id,"type":"function","function":{"name":call.name,"arguments":call.arguments}}));
            }
            msg["tool_calls"] = calls.into();
        }
        Ok(
            json!({"choices":[{"message":msg,"finish_reason":self.finish_reason}],"usage":self.usage}),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_sse_keeps_tool_arguments_reasoning_and_final_usage() {
        let frames = [
            json!({"choices":[{"delta":{"reasoning_content":"plan","tool_calls":[
                {"index":1,"id":"b","function":{"name":"read","arguments":"{"}},
                {"index":0,"id":"a","function":{"name":"re","arguments":"{\"path\":"}}
            ]}}]}),
            json!({"choices":[{"delta":{"content":"OK","reasoning_content":"!","tool_calls":[
                {"index":0,"function":{"name":"ad","arguments":"\"foo\"}"}},
                {"index":1,"function":{"arguments":"}"}}
            ]},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":4}}),
        ];
        let mut data = String::from("data: ping\n\n");
        for frame in frames {
            data.push_str(&format!("data: {frame}\n\n"));
        }
        data.push_str("data: [DONE]  \n\n");
        let response = decode_wire_envelope("chat_completions", false, &data).unwrap();
        let msg = &response["choices"][0]["message"];
        assert_eq!(msg["content"], "OK");
        assert_eq!(msg["reasoning_content"], "plan!");
        assert_eq!(msg["tool_calls"][0]["id"], "a");
        assert_eq!(msg["tool_calls"][0]["function"]["name"], "read");
        assert_eq!(
            msg["tool_calls"][0]["function"]["arguments"],
            "{\"path\":\"foo\"}"
        );
        assert_eq!(msg["tool_calls"][1]["function"]["arguments"], "{}");
        assert_eq!(response["usage"]["prompt_tokens"], 7);
    }

    #[test]
    fn interrupted_and_truncated_tools_never_become_complete() {
        let call = json!({"type":"response.output_item.done","item":{"type":"function_call","name":"bash","arguments":"{}"}});
        let chat = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"bash","arguments":"{}"}}]}}]});
        for suffix in ["", "data: [DONE]\n\n"] {
            for (wire, frame) in [("responses", &call), ("chat_completions", &chat)] {
                assert!(
                    decode_wire_envelope(wire, true, &format!("data: {frame}\n\n{suffix}"))
                        .is_err()
                );
            }
        }
        let truncated = json!({"choices":[{"delta":{},"finish_reason":"length"}]});
        assert!(decode_wire_envelope(
            "chat_completions",
            true,
            &format!("data: {chat}\n\ndata: {truncated}\n\n")
        )
        .is_err());
        assert!(decode_wire_envelope(
            "responses",
            true,
            &format!("data: {call}\n\ndata: {{\"type\":\"response.incomplete\"}}\n\n")
        )
        .is_err());
    }

    #[test]
    fn tools_require_positive_completion_signals() {
        for invalid in [
            Value::Null,
            json!(false),
            json!(""),
            json!("length"),
            json!("max_tokens"),
        ] {
            for (wire, raw) in [
                (
                    "chat_completions",
                    json!({"choices":[{"message":{"tool_calls":[{}]},"finish_reason":invalid}]}),
                ),
                (
                    "messages",
                    json!({"content":[{"type":"tool_use"}],"stop_reason":invalid}),
                ),
                (
                    "responses",
                    json!({"output":[{"type":"function_call"}],"status":invalid}),
                ),
            ] {
                assert!(decode_wire_envelope(wire, false, &raw.to_string()).is_err());
            }
        }
        for (wire, raw) in [
            (
                "chat_completions",
                json!({"choices":[{"message":{"tool_calls":[{}]}}]}),
            ),
            ("messages", json!({"content":[{"type":"tool_use"}]})),
            ("responses", json!({"output":[{"type":"function_call"}]})),
            (
                "responses",
                json!({"output":[{"type":"function_call","status":"in_progress"}],"status":"completed"}),
            ),
        ] {
            assert!(decode_wire_envelope(wire, false, &raw.to_string()).is_err());
        }
        let completed =
            json!({"type":"response.completed","response":{"output":[{"type":"function_call"}]}});
        assert!(decode_wire_envelope("responses", true, &format!("data: {completed}\n\n")).is_ok());
    }

    #[test]
    fn wrong_response_format_does_not_echo_body() {
        for data in ["<html>private</html>", "data: private\n\n", "private", ""] {
            let error = decode_wire_envelope("responses", false, data).unwrap_err();
            assert!(!error.contains("private"));
            assert!(error.contains("responses"));
        }
    }
}
