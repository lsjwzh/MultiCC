//! On-demand plain-language progress explainer ("说人话"):
//!
//! * `POST    /api/sessions/:id/explain-progress`
//! * `OPTIONS /api/sessions/:id/explain-progress`
//!
//! Reads the active turn's live execution trace (or a specified historical turn's
//! tool log) and asks the configured Aux helper model to translate dense scripts,
//! tool calls, and verification outputs into 1-glance plain Chinese. Falls back
//! cleanly to a deterministic local summary when Aux is unconfigured or times out.

#![allow(clippy::result_large_err)]

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::{
    auth_runtime,
    chat_history_file::{safe_stem, transcript_path, visit_transcript},
    js::{self, JsValue as V},
    turn_progress::live_trace::explain_context_from_history_tools,
};
use serde_json::{json, Value};
use std::path::Path;

use crate::app::{
    aux_transport,
    express::{self, RequestCtx},
    options, App,
};

const EXPLAIN_TIMEOUT_MS: u64 = 18_000;
const EXPLAIN_MAX_TOKENS: u64 = 2048;

const SYSTEM_PROMPT: &str = "\
你是一个技术执行过程「说人话」翻译官。用户正在看 AI CLI 执行任务，只看到一堆命令、脚本和工具调用，想知道它现在干到哪了、在验证什么、结果如何。
请严格根据提供的执行轨迹，用简洁、口语化、非程序员也能秒懂的中文总结，不要编造未出现的事实，不要照抄大段代码或原始命令。

不要展开长篇思考或逐条复述分析过程，直接快速得出结论并只输出一个合法 JSON 对象（不要 markdown 代码块，不要多余前后缀），字段如下：
{
  \"headline\": \"一句话概括当前阶段或结论（12~28字）\",
  \"doing\": \"2~3句大白话说明刚才/正在干什么（把复杂脚本/命令翻译成业务意图）\",
  \"verified\": [\"已验证项与结果（明确写通过/失败/关键发现，最多5条）\"],
  \"next\": \"接下来预计要做什么；如果本轮已结束，简述最终落点\"
}";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    Post,
    Options,
}

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if parts.len() != 3
        || !parts[0].eq_ignore_ascii_case("sessions")
        || !parts[2].eq_ignore_ascii_case("explain-progress")
    {
        return None;
    }
    match method.as_str() {
        "POST" => Some(Route::Post),
        "OPTIONS" => Some(Route::Options),
        _ => None,
    }
}

fn decoded_session_id(ctx: &RequestCtx) -> Result<String, Response<Body>> {
    let parts = segments(&ctx.path).ok_or_else(|| express::error(ctx, 404, "Not found"))?;
    super::download::decode_uri_component(parts[1])
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

pub async fn handle(app: &App, route: Route, ctx: &RequestCtx, body: Body) -> Response<Body> {
    let session_id = match decoded_session_id(ctx) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    if let Ok(record) = crate::ws_chat_native::lifecycle::read_record(app, &session_id).await {
        if record["taskExecutionSlot"] == true {
            return express::json(ctx, 404, &json!({ "error": "session not found" }), &[]);
        }
    }
    if route == Route::Options {
        return options(ctx, "POST");
    }
    let req_body = match express::json_body(ctx, body, express::JSON_LIMIT).await {
        Ok(v) if v.is_object() => v,
        Ok(_) => json!({}),
        Err(err) => return express::error(ctx, err.status, err.reason),
    };
    let message_id = req_body
        .get("messageId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);

    let mut context = app
        .native_chat
        .explain_progress_context(&session_id, message_id.as_deref())
        .await;

    if context.is_none() {
        let root = app.data_root.clone();
        let sid = session_id.clone();
        let mid = message_id.clone();
        context = tokio::task::spawn_blocking(move || {
            load_context_from_disk(&root, &sid, mid.as_deref())
        })
        .await
        .ok()
        .flatten();
    }

    if context.is_none() {
        if let Some(client_progress) = req_body.get("progress").filter(|v| v.is_object()) {
            context = Some(context_from_client_progress(client_progress));
        } else if let Some(reply_preview) = req_body
            .get("replyPreview")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clipped: String = reply_preview.chars().take(1500).collect();
            context = Some(json!({
                "phase": "output",
                "stageLabel": "已完成",
                "totalTools": 0,
                "runningTools": 0,
                "failedTools": 0,
                "isStreaming": false,
                "steps": [],
                "replyPreview": clipped,
            }));
        }
    }

    let Some(context) = context else {
        return express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "source": "local",
                "fallback": true,
                "generatedAt": auth_runtime::now_ms() as u64,
                "isStreaming": false,
                "totalTools": 0,
                "headline": "当前暂无可解读的执行步骤",
                "doing": "这一轮还没有产生工具调用或思考轨迹，稍等有新进展后再点刷新试试。",
                "verified": [],
                "next": "等待 CLI 输出第一步动作。",
            }),
            &[],
        );
    };

    let is_streaming = context["isStreaming"] == true;
    let total_tools = context["totalTools"].as_u64().unwrap_or(0);
    let prompt = build_user_prompt(&context);

    let aux_result = aux_transport::execute_quick_with_meta(
        app.data_root.clone(),
        app.home_dir.clone(),
        SYSTEM_PROMPT.to_string(),
        prompt,
        EXPLAIN_TIMEOUT_MS,
        EXPLAIN_MAX_TOKENS,
    )
    .await;

    let now_ms = auth_runtime::now_ms() as u64;
    match aux_result {
        Ok((raw_text, model)) => {
            let parsed = parse_explain_output(&raw_text, &context);
            express::json(
                ctx,
                200,
                &json!({
                    "ok": true,
                    "source": "aux",
                    "fallback": false,
                    "model": model,
                    "generatedAt": now_ms,
                    "isStreaming": is_streaming,
                    "totalTools": total_tools,
                    "headline": parsed.headline,
                    "doing": parsed.doing,
                    "verified": parsed.verified,
                    "next": parsed.next,
                }),
                &[],
            )
        }
        Err(err_code) => {
            let local = build_local_fallback(&context);
            express::json(
                ctx,
                200,
                &json!({
                    "ok": true,
                    "source": "local",
                    "fallback": true,
                    "auxError": humanize_aux_error(&err_code),
                    "auxErrorCode": err_code,
                    "generatedAt": now_ms,
                    "isStreaming": is_streaming,
                    "totalTools": total_tools,
                    "headline": local.headline,
                    "doing": local.doing,
                    "verified": local.verified,
                    "next": local.next,
                }),
                &[],
            )
        }
    }
}

fn load_context_from_disk(
    root: &Path,
    session_id: &str,
    message_id: Option<&str>,
) -> Option<Value> {
    if safe_stem(session_id.encode_utf16()) != session_id {
        return None;
    }
    let path = transcript_path(&root.join("chat_history"), session_id);
    if !path.is_file() {
        return None;
    }
    let mut rows: Vec<V> = Vec::new();
    if visit_transcript(&path, |row| rows.push(row)).is_err() || rows.is_empty() {
        return None;
    }
    let target_idx = if let Some(mid) = message_id {
        crate::ws_chat_native::message_id_candidates(mid)
            .into_iter()
            .find_map(|candidate| {
                rows.iter().rposition(|r| {
                    matches!(r.get("id"), Some(V::String(s)) if s.to_string_lossy() == candidate)
                })
            })
    } else {
        rows.iter().rposition(
            |r| matches!(r.get("role"), Some(V::String(s)) if s.to_string_lossy() == "assistant"),
        )
    }?;
    let row = &rows[target_idx];
    let tools = row
        .get("tools")
        .map(js::to_serde)
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    let content = match row.get("content") {
        Some(V::String(s)) => s.to_string_lossy(),
        _ => String::new(),
    };
    let user_prompt = rows[..target_idx]
        .iter()
        .rev()
        .find_map(|r| {
            let is_user =
                matches!(r.get("role"), Some(V::String(s)) if s.to_string_lossy() == "user");
            if !is_user {
                return None;
            }
            let text = match r.get("content") {
                Some(V::String(s)) => s.to_string_lossy(),
                _ => return None,
            };
            (!text.trim_start().starts_with('🔇')).then_some(text)
        })
        .unwrap_or_default();
    let mut ctx = explain_context_from_history_tools(&tools, &content);
    ctx["isStreaming"] = json!(false);
    ctx["userPrompt"] = json!(user_prompt);
    Some(ctx)
}

fn context_from_client_progress(progress: &Value) -> Value {
    let entries = progress["entries"].as_array().cloned().unwrap_or_default();
    let steps: Vec<Value> = entries
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            json!({
                "seq": i + 1,
                "toolName": e["toolName"],
                "category": e["category"],
                "title": e["title"],
                "status": e["status"],
                "outcome": e["outcome"],
                "inputPreview": e["detail"],
                "resultPreview": e["outcome"],
            })
        })
        .collect();
    json!({
        "phase": progress["phase"],
        "stageLabel": progress["stageLabel"],
        "totalTools": progress["totalTools"],
        "runningTools": progress["runningTools"],
        "failedTools": progress["failedTools"],
        "thoughtSummary": progress["thought"],
        "thoughtDetail": progress["thought"],
        "isStreaming": progress
            .get("isStreaming")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        "steps": steps,
    })
}

fn build_user_prompt(ctx: &Value) -> String {
    let mut out = String::new();
    if let Some(user_prompt) = ctx["userPrompt"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let clipped: String = user_prompt.chars().take(400).collect();
        out.push_str(&format!("【用户需求】\n{clipped}\n\n"));
    }
    let state_label = if ctx["isStreaming"] == true {
        "正在执行中"
    } else {
        "本轮已结束"
    };
    let stage = ctx["stageLabel"].as_str().unwrap_or("执行中");
    let total = ctx["totalTools"].as_u64().unwrap_or(0);
    let running = ctx["runningTools"].as_u64().unwrap_or(0);
    let failed = ctx["failedTools"].as_u64().unwrap_or(0);
    out.push_str(&format!(
        "【当前状态】{state_label} | 阶段：{stage} | 工具总步数：{total}（运行中 {running}，异常 {failed}）\n"
    ));

    if let Some(thought) = ctx["thoughtDetail"]
        .as_str()
        .or_else(|| ctx["thoughtSummary"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!("\n【模型最近思考片段】\n{thought}\n"));
    }

    if let Some(steps) = ctx["steps"].as_array().filter(|a| !a.is_empty()) {
        out.push_str("\n【最近执行步骤与结果】\n");
        for step in steps {
            let seq = step["seq"].as_u64().unwrap_or(0);
            let title = step["title"].as_str().unwrap_or("步骤");
            let status = step["status"].as_str().unwrap_or("done");
            let outcome = step["outcome"].as_str().unwrap_or("");
            let input_p = step["inputPreview"].as_str().unwrap_or("");
            let result_p = step["resultPreview"].as_str().unwrap_or("");
            out.push_str(&format!("#{seq} [{status}] {title}"));
            if !outcome.is_empty() {
                out.push_str(&format!(" => {outcome}"));
            }
            out.push('\n');
            if !input_p.is_empty() {
                out.push_str(&format!("  输入: {input_p}\n"));
            }
            if !result_p.is_empty() && result_p != outcome {
                out.push_str(&format!("  返回: {result_p}\n"));
            }
        }
    }

    if let Some(reply) = ctx["replyPreview"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if total == 0 && ctx["isStreaming"] != true {
            out.push_str(
                "\n（本轮无工具调用，请将下方最终回复提炼成非技术人员一眼看懂的几句话总结）\n",
            );
        }
        out.push_str(&format!("\n【已有正文输出片段】\n{reply}\n"));
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
struct ExplainResult {
    headline: String,
    doing: String,
    verified: Vec<String>,
    next: String,
}

fn strip_code_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(body) = after_lang.strip_suffix("```") {
            return body.trim();
        }
        return after_lang.trim();
    }
    trimmed
}

fn parse_explain_output(raw: &str, ctx: &Value) -> ExplainResult {
    let cleaned = strip_code_fences(raw);
    let candidate = if let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) {
        if end > start {
            &cleaned[start..=end]
        } else {
            cleaned
        }
    } else {
        cleaned
    };

    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(candidate) {
        let fallback = build_local_fallback(ctx);
        let headline = map
            .get("headline")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(fallback.headline);
        let doing = map
            .get("doing")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(fallback.doing);
        let verified = map
            .get("verified")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .take(6)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or(fallback.verified);
        let next = map
            .get("next")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(fallback.next);
        return ExplainResult {
            headline,
            doing,
            verified,
            next,
        };
    }

    // If the model ignored JSON formatting and answered in plain prose, keep it readable.
    let prose = cleaned.trim();
    let fallback = build_local_fallback(ctx);
    if prose.is_empty() {
        return fallback;
    }
    let first_line = prose
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(&fallback.headline);
    let headline: String = first_line.chars().take(36).collect();
    ExplainResult {
        headline,
        doing: prose.chars().take(480).collect(),
        verified: fallback.verified,
        next: String::new(),
    }
}

fn build_local_fallback(ctx: &Value) -> ExplainResult {
    let is_streaming = ctx["isStreaming"] == true;
    let stage = ctx["stageLabel"].as_str().unwrap_or("执行中");
    let total = ctx["totalTools"].as_u64().unwrap_or(0);
    let failed = ctx["failedTools"].as_u64().unwrap_or(0);
    let steps = ctx["steps"].as_array().cloned().unwrap_or_default();

    let headline = if !is_streaming {
        if failed > 0 {
            format!("本轮共执行 {total} 步（{failed} 项异常）")
        } else if total == 0 {
            "本轮答复摘要".to_string()
        } else {
            format!("本轮已完成 {total} 步工具操作")
        }
    } else if total > 0 {
        format!("{stage}（已推进到第 {total} 步）")
    } else {
        stage.to_string()
    };

    let mut doing_parts: Vec<String> = Vec::new();
    if let Some(running) = steps.iter().rev().find(|s| s["status"] == "running") {
        let title = running["title"].as_str().unwrap_or("执行工具");
        doing_parts.push(format!("当前正在：{title}。"));
    } else if let Some(last) = steps.last() {
        let title = last["title"].as_str().unwrap_or("执行步骤");
        let outcome = last["outcome"].as_str().unwrap_or("");
        if outcome.is_empty() {
            doing_parts.push(format!("最近一步：{title}。"));
        } else {
            doing_parts.push(format!("最近一步：{title}（结果：{outcome}）。"));
        }
    }
    if let Some(thought) = ctx["thoughtSummary"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        doing_parts.push(format!("模型当前思路：{thought}"));
    }
    if doing_parts.is_empty() && !is_streaming {
        if let Some(reply) = ctx["replyPreview"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let clipped: String = reply.chars().take(240).collect();
            doing_parts.push(format!("核心答复要点：{clipped}"));
        }
    }
    let doing = if doing_parts.is_empty() {
        if is_streaming {
            "正在分析上下文并规划下一步操作。".to_string()
        } else {
            "本轮直接给出文字答复，未调用外部工具。".to_string()
        }
    } else {
        doing_parts.join("\n")
    };

    let mut verified: Vec<String> = Vec::new();
    for step in steps.iter().rev() {
        if verified.len() >= 5 {
            break;
        }
        let status = step["status"].as_str().unwrap_or("");
        let cat = step["category"].as_str().unwrap_or("");
        let outcome = step["outcome"].as_str().unwrap_or("").trim();
        let title = step["title"].as_str().unwrap_or("");
        if status == "running" {
            continue;
        }
        if status == "failed" || matches!(cat, "verify" | "git" | "edit") {
            let prefix = if status == "failed" {
                "失败"
            } else {
                "通过"
            };
            let line = if outcome.is_empty() {
                format!("[{prefix}] {title}")
            } else {
                format!("[{prefix}] {title}：{outcome}")
            };
            verified.push(line);
        }
    }
    verified.reverse();

    let next = if is_streaming {
        "正在等待当前步骤或模型下一步推理完成。".to_string()
    } else {
        "本轮执行已结束，可直接查看主气泡最终答复。".to_string()
    };

    ExplainResult {
        headline,
        doing,
        verified,
        next,
    }
}

fn humanize_aux_error(code: &str) -> &'static str {
    match code {
        "aux_not_configured" | "aux_model_missing" => {
            "尚未配置 Aux 辅助模型，以下先用本地规则为你提炼大白话摘要（可在设置中配置 Aux 获取更自然解读）"
        }
        "aux_timeout" => "Aux 辅助模型响应超时，以下展示本地规则摘要",
        _ => "Aux 辅助模型暂不可用，以下展示本地规则摘要",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_post_and_options_for_explain_progress_only() {
        assert_eq!(
            claim(&Method::POST, "/api/sessions/s1/explain-progress"),
            Some(Route::Post)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/sessions/s1/explain-progress"),
            Some(Route::Options)
        );
        assert_eq!(
            claim(&Method::GET, "/api/sessions/s1/explain-progress"),
            None
        );
        assert_eq!(claim(&Method::POST, "/api/sessions/s1/other"), None);
    }

    #[test]
    fn parses_fenced_json_and_falls_back_cleanly_for_prose() {
        let ctx = json!({
            "isStreaming": true,
            "stageLabel": "正在执行验证",
            "totalTools": 3,
            "failedTools": 0,
            "steps": [
                {"seq": 1, "category": "verify", "title": "运行 Rust 测试", "status": "done", "outcome": "12 passed"}
            ]
        });

        let fenced = "```json\n{\"headline\":\"正在验证发版前状态\",\"doing\":\"刚跑完核心测试，正在确认分支状态。\",\"verified\":[\"Rust 单元测试 12 项全部通过\"],\"next\":\"准备推送并触发发版\"}\n```";
        let parsed = parse_explain_output(fenced, &ctx);
        assert_eq!(parsed.headline, "正在验证发版前状态");
        assert_eq!(parsed.verified, vec!["Rust 单元测试 12 项全部通过"]);
        assert_eq!(parsed.next, "准备推送并触发发版");

        let prose = parse_explain_output("目前已经通过了全部单元测试，接下来会推送代码。", &ctx);
        assert!(prose.doing.contains("通过了全部单元测试"));
        assert_eq!(prose.verified, vec!["[通过] 运行 Rust 测试：12 passed"]);
    }

    #[test]
    fn message_id_candidates_strip_shell_composite_prefix() {
        assert_eq!(
            crate::ws_chat_native::message_id_candidates("m_abc-123"),
            vec!["m_abc-123"]
        );
        assert_eq!(
            crate::ws_chat_native::message_id_candidates("task-726b6faa:m_abc-123"),
            vec!["task-726b6faa:m_abc-123", "m_abc-123"]
        );
        assert_eq!(
            crate::ws_chat_native::message_id_candidates("  s_shell_1:m_abc:extra  "),
            vec!["s_shell_1:m_abc:extra", "m_abc:extra"]
        );
    }

    #[test]
    fn client_progress_context_maps_progress_and_respects_streaming_flag() {
        let ctx = context_from_client_progress(&json!({
            "phase": "verify",
            "stageLabel": "正在执行验证",
            "totalTools": 2,
            "runningTools": 1,
            "failedTools": 1,
            "thought": "正在等测试结果",
            "isStreaming": false,
            "entries": [
                {
                    "toolName": "Bash",
                    "category": "verify",
                    "title": "运行核心单测",
                    "status": "running",
                    "outcome": "",
                    "detail": "cargo test -p multicc-core"
                }
            ]
        }));
        assert_eq!(ctx["isStreaming"], false);
        assert_eq!(ctx["totalTools"], 2);
        assert_eq!(ctx["failedTools"], 1);
        assert_eq!(ctx["thoughtSummary"], "正在等测试结果");
        assert_eq!(ctx["steps"][0]["title"], "运行核心单测");
        assert_eq!(
            ctx["steps"][0]["inputPreview"],
            "cargo test -p multicc-core"
        );

        let default_streaming = context_from_client_progress(&json!({
            "phase": "running",
            "entries": []
        }));
        assert_eq!(default_streaming["isStreaming"], true);
    }
}
