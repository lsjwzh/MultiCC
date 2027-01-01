use std::path::Path;

use axum::http::StatusCode;
use multicc_core::desktop_fast::{normalize_app_alias, parse_instant_intent};
use serde_json::{json, Value};

use super::drivers::grounding::{crop_to_global, locate, normalized_to_pixels};
use crate::app::App;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Instant,
    See,
    Ocr,
    Grounding,
}

#[derive(Debug, Clone)]
pub struct GroundingContext {
    pub endpoint_url: String,
    pub api_key: String,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct ActionPlan {
    pub plan_gen_id: u64,
    pub summary: String,
    pub tier: Tier,
    pub actions: Vec<Value>,
    pub target_rect: Option<[f64; 4]>,
    pub high_risk: bool,
}

#[derive(Debug, Clone)]
pub struct ExecutionOutcome {
    pub ok: bool,
    pub summary: String,
    pub stopped_reason: Option<String>,
}

#[derive(Debug)]
pub struct ExecutorError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl ExecutorError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
enum ParsedIntent {
    DirectSteps(Vec<Value>),
    PointOp {
        click_op: &'static str,
        target: String,
        type_after: Option<String>,
    },
}

fn parse_semantic_text(raw: &str) -> Option<ParsedIntent> {
    let trimmed = raw
        .trim()
        .trim_end_matches(|c: char| matches!(c, '。' | '！' | '？' | '.' | '!' | '?'))
        .trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(steps) = parse_instant_intent(trimmed) {
        return Some(ParsedIntent::DirectSteps(steps));
    }
    for prefix in ["打开应用 ", "打开软件 ", "切换到 ", "激活 ", "打开", "启动"] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let app = rest.trim();
            if !app.is_empty() && app.chars().count() <= 32 {
                return Some(ParsedIntent::DirectSteps(vec![json!({
                    "op": "activate",
                    "app": normalize_app_alias(app),
                })]));
            }
        }
    }
    for prefix in ["输入文字 ", "输入 ", "打字 ", "type "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            if !rest.is_empty() {
                return Some(ParsedIntent::DirectSteps(vec![json!({
                    "op": "type",
                    "text": rest,
                })]));
            }
        }
    }
    for prefix in ["按下 ", "按快捷键 ", "快捷键 ", "press "] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let keys = rest.trim();
            if !keys.is_empty() {
                return Some(ParsedIntent::DirectSteps(vec![json!({
                    "op": "press",
                    "keys": keys.to_ascii_lowercase(),
                })]));
            }
        }
    }
    if let Some(rest) = trimmed.strip_prefix("在") {
        for sep in ["里输入", "中输入", "内输入", "输入"] {
            if let Some((target, text)) = rest.split_once(sep) {
                let t = target.trim();
                let v = text.trim();
                if !t.is_empty() && !v.is_empty() {
                    return Some(ParsedIntent::PointOp {
                        click_op: "click",
                        target: t.to_owned(),
                        type_after: Some(v.to_owned()),
                    });
                }
            }
        }
    }
    for (prefixes, op) in [
        (&["双击 ", "双击", "double click "][..], "dclick"),
        (
            &["右键点击 ", "右键 ", "右击 ", "右键", "right click "][..],
            "rclick",
        ),
        (
            &[
                "点击 ",
                "点一下 ",
                "点按 ",
                "轻点 ",
                "点击",
                "点一下",
                "点",
                "click ",
            ][..],
            "click",
        ),
    ] {
        for p in prefixes {
            if let Some(rest) = trimmed.strip_prefix(p) {
                let target = rest.trim();
                if !target.is_empty() {
                    return Some(ParsedIntent::PointOp {
                        click_op: op,
                        target: target.to_owned(),
                        type_after: None,
                    });
                }
            }
        }
    }
    Some(ParsedIntent::PointOp {
        click_op: "click",
        target: trimmed.to_owned(),
        type_after: None,
    })
}

pub async fn plan(
    app: &App,
    session: &str,
    text: &str,
    plan_gen_id: u64,
) -> Result<ActionPlan, ExecutorError> {
    plan_with_context(app, session, text, None, plan_gen_id, None).await
}

pub async fn plan_with_context(
    app: &App,
    session: &str,
    text: &str,
    viewed_pts_us: Option<u64>,
    plan_gen_id: u64,
    grounding: Option<&GroundingContext>,
) -> Result<ActionPlan, ExecutorError> {
    let parsed = parse_semantic_text(text)
        .ok_or_else(|| ExecutorError::new("empty_intent", "指令内容为空"))?;
    match parsed {
        ParsedIntent::DirectSteps(actions) => Ok(ActionPlan {
            plan_gen_id,
            summary: text.trim().to_owned(),
            tier: Tier::Instant,
            high_risk: is_text_high_risk(text) || actions.iter().any(is_high_risk),
            target_rect: None,
            actions,
        }),
        ParsedIntent::PointOp {
            click_op,
            target,
            type_after,
        } => {
            resolve_point_plan(
                app,
                session,
                text.trim(),
                click_op,
                &target,
                type_after.as_deref(),
                viewed_pts_us,
                plan_gen_id,
                is_text_high_risk(text),
                grounding,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn plan_structured(
    app: &App,
    session: &str,
    action: &str,
    target: Option<&str>,
    value: Option<&str>,
    viewed_pts_us: Option<u64>,
    plan_gen_id: u64,
    explicit_high_risk: bool,
    grounding: Option<&GroundingContext>,
) -> Result<ActionPlan, ExecutorError> {
    let summary = match (action, target, value) {
        ("open_app", Some(t), _) => format!("打开 {t}"),
        ("type", Some(t), Some(v)) if !t.is_empty() => format!("在 {t} 输入 {v}"),
        ("type", _, Some(v)) => format!("输入 {v}"),
        ("press", _, Some(v)) => format!("按键 {v}"),
        ("scroll", _, Some(v)) => format!("滚动 {v}"),
        (_, Some(t), _) => format!("{action} {t}"),
        _ => action.to_owned(),
    };
    let high_risk = explicit_high_risk || is_text_high_risk(&summary);
    match action {
        "open_app" => {
            let app_name = target.unwrap_or_default().trim();
            if app_name.is_empty() {
                return Err(ExecutorError::new(
                    "invalid_tool",
                    "open_app 缺少目标应用名",
                ));
            }
            Ok(ActionPlan {
                plan_gen_id,
                summary,
                tier: Tier::Instant,
                actions: vec![json!({"op": "activate", "app": normalize_app_alias(app_name)})],
                target_rect: None,
                high_risk,
            })
        }
        "press" => {
            let keys = value.or(target).unwrap_or_default().trim();
            if keys.is_empty() {
                return Err(ExecutorError::new("invalid_tool", "press 缺少按键名"));
            }
            Ok(ActionPlan {
                plan_gen_id,
                summary,
                tier: Tier::Instant,
                actions: vec![json!({"op": "press", "keys": keys.to_ascii_lowercase()})],
                target_rect: None,
                high_risk,
            })
        }
        "scroll" => {
            let dir = value.or(target).unwrap_or("down").to_ascii_lowercase();
            let amount = if dir.contains("up") || dir.contains("上") {
                6
            } else {
                -6
            };
            Ok(ActionPlan {
                plan_gen_id,
                summary,
                tier: Tier::Instant,
                actions: vec![json!({"op": "scroll", "autoPoint": true, "amount": amount})],
                target_rect: None,
                high_risk,
            })
        }
        "type" if target.map(|t| t.trim().is_empty()).unwrap_or(true) => {
            let text = value.unwrap_or_default();
            Ok(ActionPlan {
                plan_gen_id,
                summary,
                tier: Tier::Instant,
                actions: vec![json!({"op": "type", "text": text})],
                target_rect: None,
                high_risk,
            })
        }
        "double_click" | "dclick" => {
            resolve_point_plan(
                app,
                session,
                &summary,
                "dclick",
                target.unwrap_or_default(),
                None,
                viewed_pts_us,
                plan_gen_id,
                high_risk,
                grounding,
            )
            .await
        }
        "right_click" | "rclick" => {
            resolve_point_plan(
                app,
                session,
                &summary,
                "rclick",
                target.unwrap_or_default(),
                None,
                viewed_pts_us,
                plan_gen_id,
                high_risk,
                grounding,
            )
            .await
        }
        "type" => {
            resolve_point_plan(
                app,
                session,
                &summary,
                "click",
                target.unwrap_or_default(),
                value,
                viewed_pts_us,
                plan_gen_id,
                high_risk,
                grounding,
            )
            .await
        }
        _ => {
            resolve_point_plan(
                app,
                session,
                &summary,
                "click",
                target.unwrap_or_default(),
                None,
                viewed_pts_us,
                plan_gen_id,
                high_risk,
                grounding,
            )
            .await
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn resolve_point_plan(
    app: &App,
    session: &str,
    summary: &str,
    click_op: &str,
    target: &str,
    type_after: Option<&str>,
    viewed_pts_us: Option<u64>,
    plan_gen_id: u64,
    high_risk: bool,
    grounding: Option<&GroundingContext>,
) -> Result<ActionPlan, ExecutorError> {
    let query = target.trim();
    if query.is_empty() {
        return Err(ExecutorError::new("empty_target", "缺少定位目标"));
    }

    // L1: Accessibility tree (`see`)
    if let Ok(see) = agent_rpc(
        app,
        json!({"op": "see", "session": session, "maxElements": 250}),
    )
    .await
    {
        if let Some((cx, cy, rect)) = match_see_element(&see, query) {
            return Ok(ActionPlan {
                plan_gen_id,
                summary: summary.to_owned(),
                tier: Tier::See,
                actions: build_point_steps(click_op, cx, cy, type_after),
                target_rect: Some(rect),
                high_risk,
            });
        }
    }

    // L2: Local Apple Vision `.accurate` OCR via MultiCCAgent
    let mut ocr_req = json!({"op": "ocr", "session": session, "query": query, "limit": 20});
    if let Some(pts) = viewed_pts_us {
        ocr_req["targetPtsUs"] = json!(pts);
    }
    if let Ok(ocr) = agent_rpc(app, ocr_req).await {
        if let Some((cx, cy, rect)) = match_ocr_item(&ocr) {
            return Ok(ActionPlan {
                plan_gen_id,
                summary: summary.to_owned(),
                tier: Tier::Ocr,
                actions: build_point_steps(click_op, cx, cy, type_after),
                target_rect: Some(rect),
                high_risk,
            });
        }
    }

    // L3: Cloud / local VLM Grounding on `frame-tap` JPEG
    if let Some(ctx) = grounding {
        if !ctx.endpoint_url.is_empty() {
            let frame = frame_tap(app, session, viewed_pts_us).await?;
            if let Some(jpeg_b64) = frame.get("jpegBase64").and_then(Value::as_str) {
                let crop = parse_rect4(frame.get("cropRect")).unwrap_or([0.0, 0.0, 1280.0, 800.0]);
                if let Ok(pt) =
                    locate(&ctx.endpoint_url, &ctx.api_key, &ctx.model, jpeg_b64, query).await
                {
                    let local_px = normalized_to_pixels(pt, crop[2] as f32, crop[3] as f32);
                    let global = crop_to_global(
                        local_px,
                        [
                            crop[0] as f32,
                            crop[1] as f32,
                            crop[2] as f32,
                            crop[3] as f32,
                        ],
                    );
                    let cx = global[0].round() as f64;
                    let cy = global[1].round() as f64;
                    return Ok(ActionPlan {
                        plan_gen_id,
                        summary: summary.to_owned(),
                        tier: Tier::Grounding,
                        actions: build_point_steps(click_op, cx, cy, type_after),
                        target_rect: Some([cx - 24.0, cy - 18.0, 48.0, 36.0]),
                        high_risk,
                    });
                }
            }
        }
    }

    Err(ExecutorError::new(
        "target_not_found",
        format!("未能在当前屏幕定位到「{query}」"),
    ))
}

fn build_point_steps(click_op: &str, cx: f64, cy: f64, type_after: Option<&str>) -> Vec<Value> {
    let mut step = match click_op {
        "dclick" => {
            json!({"op": "click", "x": cx.round() as i64, "y": cy.round() as i64, "clicks": 2})
        }
        "rclick" => {
            json!({"op": "click", "x": cx.round() as i64, "y": cy.round() as i64, "button": "right"})
        }
        _ => json!({"op": "click", "x": cx.round() as i64, "y": cy.round() as i64}),
    };
    step["overlay"] = json!(true);
    let mut steps = vec![step];
    if let Some(text) = type_after.filter(|v| !v.is_empty()) {
        steps.push(json!({"op": "wait", "ms": 60}));
        steps.push(json!({"op": "type", "text": text}));
    }
    steps
}

fn match_see_element(see: &Value, query: &str) -> Option<(f64, f64, [f64; 4])> {
    let elements = see.get("elements")?.as_array()?;
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return None;
    }
    let mut best: Option<(i32, [f64; 4])> = None;
    for el in elements {
        let rect = parse_rect4(el.get("frame"))?;
        if rect[2] < 4.0 || rect[3] < 4.0 {
            continue;
        }
        let mut score = 0;
        for key in ["label", "title", "value", "ident"] {
            if let Some(val) = el.get(key).and_then(Value::as_str) {
                let low = val.trim().to_lowercase();
                if low == q {
                    score = score.max(100);
                } else if low.starts_with(&q) {
                    score = score.max(80);
                } else if low.contains(&q)
                    || (q.chars().count() >= 2 && q.contains(&low) && !low.is_empty())
                {
                    score = score.max(60);
                }
            }
        }
        if score > 0 {
            if el.get("actionable").and_then(Value::as_bool) != Some(false) {
                score += 5;
            }
            if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
                best = Some((score, rect));
            }
        }
    }
    let (_, rect) = best?;
    Some((rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0, rect))
}

fn match_ocr_item(ocr: &Value) -> Option<(f64, f64, [f64; 4])> {
    if ocr.get("ok") != Some(&Value::Bool(true)) {
        return None;
    }
    let item = ocr.get("items")?.as_array()?.first()?;
    let rect = parse_rect4(item.get("frame")).unwrap_or([0.0, 0.0, 48.0, 28.0]);
    if let Some(center) = item.get("center").and_then(Value::as_array) {
        if center.len() >= 2 {
            if let (Some(cx), Some(cy)) = (center[0].as_f64(), center[1].as_f64()) {
                return Some((cx, cy, rect));
            }
        }
    }
    Some((rect[0] + rect[2] / 2.0, rect[1] + rect[3] / 2.0, rect))
}

fn parse_rect4(raw: Option<&Value>) -> Option<[f64; 4]> {
    let arr = raw?.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    Some([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

fn is_text_high_risk(text: &str) -> bool {
    let lower = text.to_lowercase();
    [
        "删除",
        "移除",
        "清空",
        "格式化",
        "付款",
        "支付",
        "转账",
        "购买",
        "下单",
        "卸载",
        "发送给",
        "确认发送",
        "提交订单",
        "delete",
        "remove",
        "purchase",
        "pay",
        "transfer",
        "uninstall",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn is_high_risk(action: &Value) -> bool {
    is_text_high_risk(&action.to_string())
}

pub async fn execute(
    app: &App,
    session: &str,
    plan: &ActionPlan,
) -> Result<ExecutionOutcome, ExecutorError> {
    if plan.actions.is_empty() {
        return Ok(ExecutionOutcome {
            ok: false,
            summary: format!("无可执行的动作：{}", plan.summary),
            stopped_reason: Some("empty-actions".into()),
        });
    }
    let reply = agent_rpc(
        app,
        json!({
            "op": "batch",
            "session": session,
            "planGenId": plan.plan_gen_id,
            "overlay": true,
            "steps": plan.actions,
        }),
    )
    .await?;
    let ok = reply.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let stopped_reason = reply
        .get("stoppedReason")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let summary = match stopped_reason.as_deref() {
        Some("remote-user-takeover") => "检测到真人远控接管，AI 已让出鼠标键盘".to_owned(),
        Some("voice-barge-in") => "已响应语音打断并中止当前动作".to_owned(),
        Some(reason) if !ok => format!("动作中止（{reason}）：{}", plan.summary),
        _ if ok => format!("已执行：{}", plan.summary),
        _ => reply
            .get("message")
            .or_else(|| reply.get("error"))
            .and_then(Value::as_str)
            .unwrap_or("桌面动作执行失败")
            .to_owned(),
    };
    Ok(ExecutionOutcome {
        ok,
        summary,
        stopped_reason,
    })
}

pub async fn show_overlay(
    app: &App,
    rect: Option<[f64; 4]>,
    label: &str,
    duration_ms: u64,
) -> Result<Value, ExecutorError> {
    let [x, y, w, h] = rect.unwrap_or([520.0, 320.0, 220.0, 56.0]);
    agent_rpc(
        app,
        json!({
            "op": "overlay",
            "x": x,
            "y": y,
            "w": w,
            "h": h,
            "label": label,
            "ms": duration_ms,
        }),
    )
    .await
}

pub async fn tap_acquire(app: &App, session: &str) -> Result<Value, ExecutorError> {
    agent_rpc(
        app,
        json!({"op": "tap-acquire", "session": session, "ttlMs": 60_000, "maxFps": 2}),
    )
    .await
}

pub async fn tap_release(app: &App, session: &str) -> Result<Value, ExecutorError> {
    agent_rpc(app, json!({"op": "tap-release", "session": session})).await
}

pub async fn frame_tap(
    app: &App,
    session: &str,
    target_pts_us: Option<u64>,
) -> Result<Value, ExecutorError> {
    let mut req = json!({
        "op": "frame-tap",
        "session": session,
        "minDirtyRatio": 0.005,
        "maxDimension": 1024,
        "quality": 0.70,
    });
    if let Some(pts) = target_pts_us {
        req["targetPtsUs"] = json!(pts);
    }
    agent_rpc(app, req).await
}

#[cfg(unix)]
pub async fn agent_rpc(app: &App, request: Value) -> Result<Value, ExecutorError> {
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let path = std::env::var_os("MULTICC_AGENT_SOCK")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".multicc/agent/agent.sock"));
    let mut stream = tokio::time::timeout(
        Duration::from_secs(4),
        tokio::net::UnixStream::connect(&path),
    )
    .await
    .map_err(|_| ExecutorError::new("agent_timeout", "MultiCC Agent 连接超时"))
    .and_then(|result| result.map_err(|e| ExecutorError::new("agent_offline", e.to_string())))?;
    stream
        .write_all(format!("{request}\n").as_bytes())
        .await
        .map_err(|e| ExecutorError::new("agent_io", e.to_string()))?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .await
        .map_err(|e| ExecutorError::new("agent_io", e.to_string()))?;
    serde_json::from_str(line.trim())
        .map_err(|e| ExecutorError::new("agent_invalid_reply", e.to_string()))
}

#[cfg(not(unix))]
pub async fn agent_rpc(_app: &App, _request: Value) -> Result<Value, ExecutorError> {
    Err(ExecutorError::new(
        "agent_unsupported",
        "当前平台没有 MultiCC Agent socket",
    ))
}

pub async fn cancel(app: &App, session: &str, plan_gen_id: u64) -> Result<Value, ExecutorError> {
    agent_rpc(
        app,
        json!({"op": "cancel-plan", "session": session, "planGenId": plan_gen_id}),
    )
    .await
}

pub async fn overlay_hide(app: &App) -> Result<Value, ExecutorError> {
    agent_rpc(app, json!({"op": "overlay-hide"})).await
}

pub async fn agent_status(app: &App) -> Result<Value, ExecutorError> {
    agent_rpc(app, json!({"op": "status"})).await
}

pub fn agent_socket_exists(app: &App) -> bool {
    let path = std::env::var_os("MULTICC_AGENT_SOCK")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".multicc/agent/agent.sock"));
    Path::new(&path).exists()
}
