use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

use super::drivers::dashscope_omni::{RealtimeUpstream, UpstreamCommand, UpstreamEvent};
use super::executor::{self, ActionPlan, GroundingContext};
use super::protocol::{
    decode_audio, encode_audio, encode_control, AudioFrame, CODEC_PCM16_24K, KIND_DOWN,
};
use super::visual_ring::{VisualFrame, VisualRing};
use super::State;
use crate::app::express::{self, RequestCtx};
use crate::app::skydive_routes::reveal_opt;
use crate::app::App;
use crate::ws_chat;

pub const IDLE_DISCONNECT: Duration = Duration::from_secs(45);
const CONFIRM_TIMEOUT: Duration = Duration::from_millis(4500);
const PREROLL_CAP_BYTES: usize = 19_200; // 600ms @ 16kHz PCM16

struct PendingConfirm {
    confirm_id: String,
    plan: ActionPlan,
    call_id: Option<String>,
    expires_at: Instant,
}

async fn grounding_ctx_for(app: &App, state: &State) -> Option<GroundingContext> {
    let cfg = state.config.lock().await.clone();
    if cfg.grounding_mode == "disabled" {
        return None;
    }
    let vault = app.auth.local_vault();
    if !cfg.grounding_base_url.trim().is_empty() {
        let key = reveal_opt(vault, cfg.grounding_secret_name.clone())
            .await
            .unwrap_or_default();
        return Some(GroundingContext {
            endpoint_url: cfg.grounding_base_url.clone(),
            api_key: key,
            model: cfg.grounding_model.clone(),
        });
    }
    if cfg.grounding_mode == "follow_omni" && cfg.omni_provider == "dashscope" {
        let key = reveal_opt(vault, cfg.dashscope_secret_name.clone()).await?;
        return Some(GroundingContext {
            endpoint_url: "https://dashscope.aliyuncs.com/compatible-mode/v1".into(),
            api_key: key,
            model: "qwen2.5-vl-72b-instruct".into(),
        });
    }
    let key = reveal_opt(vault, cfg.grounding_secret_name.clone()).await?;
    Some(GroundingContext {
        endpoint_url: "https://ark.cn-beijing.volces.com/api/v3".into(),
        api_key: key,
        model: cfg.grounding_model,
    })
}

async fn ensure_upstream(
    app: &App,
    state: &State,
    upstream: &mut Option<RealtimeUpstream>,
    upstream_rx: &mut Option<mpsc::UnboundedReceiver<UpstreamEvent>>,
) -> Result<(), String> {
    if upstream.is_some() {
        return Ok(());
    }
    let cfg = state.config.lock().await.clone();
    if cfg.omni_provider != "dashscope" {
        return Err("当前实时双向音频流默认走百炼 Omni，可在设置中切换或使用文本指令".into());
    }
    let Some(key) = reveal_opt(app.auth.local_vault(), cfg.dashscope_secret_name).await else {
        return Err("尚未配置百炼 DashScope API Key".into());
    };
    let (client, rx) = RealtimeUpstream::connect(&cfg.omni_model, &cfg.voice, &key).await?;
    *upstream = Some(client);
    *upstream_rx = Some(rx);
    Ok(())
}

fn push_preroll(buf: &mut VecDeque<u8>, pcm: &[u8]) {
    for &b in pcm {
        if buf.len() >= PREROLL_CAP_BYTES {
            buf.pop_front();
        }
        buf.push_back(b);
    }
}

fn drain_preroll(buf: &mut VecDeque<u8>) -> Vec<u8> {
    let keep = buf.len().min(16_000); // newest 500ms
    let skip = buf.len().saturating_sub(keep);
    for _ in 0..skip {
        buf.pop_front();
    }
    buf.drain(..).collect()
}

pub async fn handle_ws(app: Arc<App>, state: Arc<State>, request: Request<Body>) -> Response<Body> {
    let builder = match ws_chat::respond(&request) {
        Ok(builder) => builder,
        Err(response) => return *response,
    };
    let upgrade = hyper::upgrade::on(request);
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let mut socket = tokio_tungstenite::WebSocketStream::from_raw_socket(
            hyper_util::rt::TokioIo::new(io),
            tokio_tungstenite::tungstenite::protocol::Role::Server,
            None,
        )
        .await;

        let mut device_id = format!("skydive-{}", crate::app::now_ms());
        let (revoke_tx, mut revoke_rx) = mpsc::unbounded_channel::<String>();
        let mut backend_rx = state.backend.subscribe();
        let mut has_mic = false;
        if state.active_device.lock().await.is_none() {
            state
                .acquire_mic(device_id.clone(), revoke_tx.clone())
                .await;
            has_mic = true;
            let _ = executor::tap_acquire(&app, &device_id).await;
        }

        let cfg = state.config.lock().await.clone();
        let mut tts_gen_id: u16 = 0;
        let mut down_seq: u32 = 0;
        let mut plan_gen_id: u64 = 0;
        let mut viewed_pts_us: Option<u64> = None;
        let mut visual_ring = VisualRing::default();
        let mut preroll: VecDeque<u8> = VecDeque::with_capacity(PREROLL_CAP_BYTES);
        let mut pending_confirm: Option<PendingConfirm> = None;
        let mut upstream: Option<RealtimeUpstream> = None;
        let mut upstream_rx: Option<mpsc::UnboundedReceiver<UpstreamEvent>> = None;
        let mut last_frame_pushed_at = Instant::now() - Duration::from_secs(5);
        let mut audio_bytes_acc: usize = 0;

        let _ = socket
            .send(Message::Text(
                encode_control(
                    "session.state",
                    json!({
                        "state": if has_mic { "active" } else { "standby" },
                        "micOwner": state.active_device.lock().await.clone().unwrap_or_default(),
                        "omniProvider": cfg.omni_provider,
                        "ttsGenId": tts_gen_id,
                    }),
                )
                .into(),
            ))
            .await;

        let idle_timeout = if cfg.idle_disconnect_sec == 0 {
            Duration::from_secs(cfg.max_continuous_minutes.max(1) * 60)
        } else {
            Duration::from_secs(cfg.idle_disconnect_sec)
        };
        let mut last_activity = Instant::now();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = tick.tick() => {
                    if last_activity.elapsed() >= idle_timeout {
                        let _ = socket.send(Message::Text(
                            encode_control("session.state", json!({
                                "state": "standby",
                                "message": "静默超时已自动休眠省电",
                                "ttsGenId": tts_gen_id,
                            })).into()
                        )).await;
                        break;
                    }
                    if let Some(pending) = pending_confirm.as_ref() {
                        if Instant::now() >= pending.expires_at {
                            let expired = pending_confirm.take().unwrap();
                            let _ = executor::overlay_hide(&app).await;
                            let _ = socket.send(Message::Text(
                                encode_control("action.result", json!({
                                    "planGenId": expired.plan.plan_gen_id,
                                    "ok": false,
                                    "summary": "高危确认已超时自动取消",
                                })).into()
                            )).await;
                            if let (Some(call_id), Some(up)) = (expired.call_id, upstream.as_ref()) {
                                let _ = up.tx.send(UpstreamCommand::ToolOutput {
                                    call_id,
                                    output: json!({"ok": false, "error": "user_confirmation_timeout"}).to_string(),
                                });
                            }
                        }
                    }
                }
                Some(revoked_by) = revoke_rx.recv() => {
                    has_mic = false;
                    if let Some(up) = upstream.take() {
                        let _ = up.tx.send(UpstreamCommand::Close);
                    }
                    upstream_rx = None;
                    let _ = socket.send(Message::Text(
                        encode_control("mic.revoked", json!({ "by": revoked_by })).into()
                    )).await;
                }
                Ok(notice) = backend_rx.recv() => {
                    let _ = socket.send(Message::Text(
                        encode_control("backend.notice", serde_json::to_value(notice).unwrap_or_else(|_| json!({}))).into()
                    )).await;
                }
                Some(evt) = async {
                    match upstream_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    last_activity = Instant::now();
                    match evt {
                        UpstreamEvent::ReplyStarted => {
                            tts_gen_id = tts_gen_id.wrapping_add(1);
                            down_seq = 0;
                            let _ = socket.send(Message::Text(
                                encode_control("reply.start", json!({ "genId": tts_gen_id })).into()
                            )).await;
                        }
                        UpstreamEvent::AudioDelta(pcm) => {
                            let bin = encode_audio(&AudioFrame {
                                kind: KIND_DOWN,
                                codec: CODEC_PCM16_24K,
                                gen_id: tts_gen_id,
                                seq: down_seq,
                                pcm,
                            });
                            down_seq = down_seq.wrapping_add(1);
                            if socket.send(Message::Binary(bin.into())).await.is_err() {
                                break;
                            }
                        }
                        UpstreamEvent::ReplyDone => {
                            let _ = socket.send(Message::Text(
                                encode_control("reply.done", json!({ "genId": tts_gen_id })).into()
                            )).await;
                        }
                        UpstreamEvent::UserTranscript(text) => {
                            let _ = socket.send(Message::Text(
                                encode_control("transcript.user", json!({ "text": text })).into()
                            )).await;
                        }
                        UpstreamEvent::AssistantTranscript(text) => {
                            let _ = socket.send(Message::Text(
                                encode_control("transcript.assistant", json!({ "text": text })).into()
                            )).await;
                        }
                        UpstreamEvent::UserSpeechStarted => {
                            let _ = executor::cancel(&app, &device_id, plan_gen_id).await;
                            let _ = socket.send(Message::Text(
                                encode_control("reply.done", json!({ "genId": tts_gen_id })).into()
                            )).await;
                        }
                        UpstreamEvent::ToolCall { call_id, arguments, .. } => {
                            plan_gen_id = plan_gen_id.saturating_add(1);
                            let action = arguments.get("action").and_then(Value::as_str).unwrap_or("click");
                            let target = arguments.get("target").and_then(Value::as_str);
                            let value = arguments.get("value").and_then(Value::as_str);
                            let explicit_risk = arguments.get("high_risk").and_then(Value::as_bool).unwrap_or(false);
                            let gctx = grounding_ctx_for(&app, &state).await;
                            let anchor = visual_ring.by_anchor(viewed_pts_us).map(|f| f.pts_us).or(viewed_pts_us);
                            match executor::plan_structured(
                                &app, &device_id, action, target, value, anchor, plan_gen_id, explicit_risk, gctx.as_ref()
                            ).await {
                                Ok(plan) => {
                                    let tier = format!("{:?}", plan.tier).to_ascii_lowercase();
                                    let _ = socket.send(Message::Text(
                                        encode_control("action.preview", json!({
                                            "planGenId": plan.plan_gen_id,
                                            "summary": plan.summary,
                                            "tier": tier,
                                            "rect": plan.target_rect,
                                        })).into()
                                    )).await;
                                    if plan.high_risk && state.config.lock().await.confirm_high_risk {
                                        let _ = executor::show_overlay(&app, plan.target_rect, &plan.summary, 4500).await;
                                        let cid = plan.plan_gen_id.to_string();
                                        let _ = socket.send(Message::Text(
                                            encode_control("action.confirm_required", json!({
                                                "confirmId": cid,
                                                "label": plan.summary,
                                                "rect": plan.target_rect,
                                                "expiresMs": 4500,
                                            })).into()
                                        )).await;
                                        pending_confirm = Some(PendingConfirm {
                                            confirm_id: cid,
                                            plan,
                                            call_id: Some(call_id),
                                            expires_at: Instant::now() + CONFIRM_TIMEOUT,
                                        });
                                    } else {
                                        let outcome = executor::execute(&app, &device_id, &plan).await;
                                        let (ok, summary, stopped) = match outcome {
                                            Ok(o) => (o.ok, o.summary, o.stopped_reason),
                                            Err(e) => (false, e.message, Some(e.code.to_owned())),
                                        };
                                        if stopped.as_deref() == Some("remote-user-takeover") {
                                            let _ = socket.send(Message::Text(
                                                encode_control("control.yielded", json!({"by": "remote-screen", "reason": "remote-user-takeover"})).into()
                                            )).await;
                                        }
                                        let _ = socket.send(Message::Text(
                                            encode_control("action.result", json!({
                                                "planGenId": plan.plan_gen_id,
                                                "ok": ok,
                                                "summary": summary,
                                                "stoppedReason": stopped,
                                            })).into()
                                        )).await;
                                        if let Some(up) = upstream.as_ref() {
                                            let _ = up.tx.send(UpstreamCommand::ToolOutput {
                                                call_id,
                                                output: json!({"ok": ok, "summary": summary, "stoppedReason": stopped}).to_string(),
                                            });
                                        }
                                    }
                                }
                                Err(err) => {
                                    let _ = socket.send(Message::Text(
                                        encode_control("action.result", json!({
                                            "planGenId": plan_gen_id,
                                            "ok": false,
                                            "summary": err.message,
                                        })).into()
                                    )).await;
                                    if let Some(up) = upstream.as_ref() {
                                        let _ = up.tx.send(UpstreamCommand::ToolOutput {
                                            call_id,
                                            output: json!({"ok": false, "error": err.message}).to_string(),
                                        });
                                    }
                                }
                            }
                        }
                        UpstreamEvent::Error(msg) => {
                            let _ = socket.send(Message::Text(
                                encode_control("session.state", json!({
                                    "state": "error",
                                    "message": msg,
                                    "ttsGenId": tts_gen_id,
                                })).into()
                            )).await;
                        }
                        UpstreamEvent::Closed => {
                            upstream = None;
                            upstream_rx = None;
                        }
                    }
                }
                incoming = socket.next() => {
                    let Some(Ok(message)) = incoming else { break };
                    last_activity = Instant::now();
                    match message {
                        Message::Binary(bytes) => {
                            let Ok(frame) = decode_audio(&bytes) else { continue };
                            if frame.pcm.is_empty() { continue; }
                            push_preroll(&mut preroll, &frame.pcm);
                            if !has_mic { continue; }
                            audio_bytes_acc += frame.pcm.len();
                            if audio_bytes_acc >= 32_000 {
                                state.record_audio_bytes(audio_bytes_acc).await;
                                audio_bytes_acc = 0;
                            }
                            if upstream.is_none() {
                                if ensure_upstream(&app, &state, &mut upstream, &mut upstream_rx).await.is_ok() {
                                    let flushed = drain_preroll(&mut preroll);
                                    if let Some(up) = upstream.as_ref() {
                                        if !flushed.is_empty() {
                                            let _ = up.tx.send(UpstreamCommand::AppendAudio(flushed));
                                        }
                                    }
                                }
                            } else if let Some(up) = upstream.as_ref() {
                                let _ = up.tx.send(UpstreamCommand::AppendAudio(frame.pcm));
                            }
                            // Dirty-checked 1fps screen frame sync anchored to client viewedPtsUs
                            let policy = state.config.lock().await.frame_policy.clone();
                            if policy != "manual_only" && last_frame_pushed_at.elapsed() >= Duration::from_secs(1) {
                                last_frame_pushed_at = Instant::now();
                                if let Ok(tap) = executor::frame_tap(&app, &device_id, viewed_pts_us).await {
                                    if let Some(b64) = tap.get("jpegBase64").and_then(Value::as_str) {
                                        let pts = tap.get("ptsUs").and_then(Value::as_u64).unwrap_or(0);
                                        let size = tap.get("logicalSize").and_then(Value::as_array)
                                            .and_then(|a| Some([a.first()?.as_u64()? as u32, a.get(1)?.as_u64()? as u32]))
                                            .unwrap_or([1280, 800]);
                                        if let Ok(jpeg) = base64::engine::general_purpose::STANDARD.decode(b64) {
                                            visual_ring.push(VisualFrame { pts_us: pts, jpeg, logical_size: size });
                                        }
                                        state.record_visual_frame().await;
                                        if let Some(up) = upstream.as_ref() {
                                            let _ = up.tx.send(UpstreamCommand::AppendImageJpeg(b64.to_owned()));
                                        }
                                    }
                                }
                            }
                        }
                        Message::Text(text) => {
                            let Ok(frame) = serde_json::from_str::<Value>(&text) else { continue };
                            let Some(kind) = frame.get("t").and_then(Value::as_str) else { continue };
                            if let Some(pts) = frame.get("viewedPtsUs").and_then(Value::as_u64) {
                                viewed_pts_us = Some(pts);
                            }
                            match kind {
                                "mic.acquire" => {
                                    if let Some(requested_id) = frame.get("deviceId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                        if requested_id != device_id {
                                            state.release_mic(&device_id).await;
                                            device_id = requested_id.to_owned();
                                        }
                                    }
                                    state.acquire_mic(device_id.clone(), revoke_tx.clone()).await;
                                    has_mic = true;
                                    let _ = executor::tap_acquire(&app, &device_id).await;
                                    let _ = socket.send(Message::Text(
                                        encode_control("session.state", json!({
                                            "state": "active",
                                            "micOwner": device_id,
                                            "ttsGenId": tts_gen_id,
                                        })).into()
                                    )).await;
                                }
                                "mic.release" => break,
                                "wake" => {
                                    if has_mic && ensure_upstream(&app, &state, &mut upstream, &mut upstream_rx).await.is_ok() {
                                        let flushed = drain_preroll(&mut preroll);
                                        if let (Some(up), false) = (upstream.as_ref(), flushed.is_empty()) {
                                            let _ = up.tx.send(UpstreamCommand::AppendAudio(flushed));
                                        }
                                    }
                                    let _ = socket.send(Message::Text(
                                        encode_control("session.state", json!({
                                            "state": if has_mic { "active" } else { "standby" },
                                            "micOwner": device_id,
                                            "ttsGenId": tts_gen_id,
                                        })).into()
                                    )).await;
                                }
                                "barge_in" => {
                                    let cut = frame.get("cutGenId").and_then(Value::as_u64).unwrap_or(tts_gen_id as u64);
                                    if let Some(up) = upstream.as_ref() {
                                        let _ = up.tx.send(UpstreamCommand::CancelResponse);
                                    }
                                    let _ = executor::cancel(&app, &device_id, plan_gen_id).await;
                                    let _ = executor::overlay_hide(&app).await;
                                    let _ = socket.send(Message::Text(
                                        encode_control("reply.done", json!({ "genId": cut })).into()
                                    )).await;
                                }
                                "cancel-plan" => {
                                    let requested = frame.get("planGenId").and_then(Value::as_u64).unwrap_or(plan_gen_id);
                                    let _ = executor::cancel(&app, &device_id, requested).await;
                                }
                                "action.abort" => {
                                    let req_id = frame.get("confirmId").and_then(Value::as_str);
                                    let matches = pending_confirm
                                        .as_ref()
                                        .map(|p| req_id.map(|id| id == p.confirm_id).unwrap_or(true))
                                        .unwrap_or(false);
                                    let aborted = if matches { pending_confirm.take() } else { None };
                                    let _ = executor::overlay_hide(&app).await;
                                    let gid = aborted.as_ref().map(|p| p.plan.plan_gen_id).unwrap_or(plan_gen_id);
                                    let _ = socket.send(Message::Text(
                                        encode_control("action.result", json!({
                                            "planGenId": gid,
                                            "ok": false,
                                            "summary": "已取消高危操作",
                                        })).into()
                                    )).await;
                                    if let (Some(call_id), Some(up)) = (aborted.and_then(|p| p.call_id), upstream.as_ref()) {
                                        let _ = up.tx.send(UpstreamCommand::ToolOutput {
                                            call_id,
                                            output: json!({"ok": false, "error": "user_aborted"}).to_string(),
                                        });
                                    }
                                }
                                "action.confirm" => {
                                    if let Some(pending) = pending_confirm.take() {
                                        let _ = executor::overlay_hide(&app).await;
                                        if Instant::now() > pending.expires_at {
                                            let _ = socket.send(Message::Text(
                                                encode_control("action.result", json!({
                                                    "planGenId": pending.plan.plan_gen_id,
                                                    "ok": false,
                                                    "summary": "确认已过期，请重新下达指令",
                                                })).into()
                                            )).await;
                                        } else {
                                            let outcome = executor::execute(&app, &device_id, &pending.plan).await;
                                            let (ok, summary, stopped) = match outcome {
                                                Ok(o) => (o.ok, o.summary, o.stopped_reason),
                                                Err(e) => (false, e.message, Some(e.code.to_owned())),
                                            };
                                            let _ = socket.send(Message::Text(
                                                encode_control("action.result", json!({
                                                    "planGenId": pending.plan.plan_gen_id,
                                                    "ok": ok,
                                                    "summary": summary,
                                                    "stoppedReason": stopped,
                                                })).into()
                                            )).await;
                                            if let (Some(call_id), Some(up)) = (pending.call_id, upstream.as_ref()) {
                                                let _ = up.tx.send(UpstreamCommand::ToolOutput {
                                                    call_id,
                                                    output: json!({"ok": ok, "summary": summary}).to_string(),
                                                });
                                            }
                                        }
                                    } else {
                                        let _ = socket.send(Message::Text(
                                            encode_control("action.result", json!({
                                                "planGenId": plan_gen_id,
                                                "ok": false,
                                                "summary": "当前没有待确认的操作",
                                            })).into()
                                        )).await;
                                    }
                                }
                                "text.input" => {
                                    let text = frame.get("text").and_then(Value::as_str).unwrap_or_default();
                                    plan_gen_id = plan_gen_id.saturating_add(1);
                                    let gctx = grounding_ctx_for(&app, &state).await;
                                    let anchor = visual_ring.by_anchor(viewed_pts_us).map(|f| f.pts_us).or(viewed_pts_us);
                                    match executor::plan_with_context(&app, &device_id, text, anchor, plan_gen_id, gctx.as_ref()).await {
                                        Ok(plan) => {
                                            let tier = format!("{:?}", plan.tier).to_ascii_lowercase();
                                            let _ = socket.send(Message::Text(
                                                encode_control("action.preview", json!({
                                                    "planGenId": plan.plan_gen_id,
                                                    "summary": plan.summary,
                                                    "tier": tier,
                                                    "rect": plan.target_rect,
                                                })).into()
                                            )).await;
                                            if plan.high_risk && state.config.lock().await.confirm_high_risk {
                                                let _ = executor::show_overlay(&app, plan.target_rect, &plan.summary, 4500).await;
                                                let cid = plan.plan_gen_id.to_string();
                                                let _ = socket.send(Message::Text(
                                                    encode_control("action.confirm_required", json!({
                                                        "confirmId": cid,
                                                        "label": plan.summary,
                                                        "rect": plan.target_rect,
                                                        "expiresMs": 4500,
                                                    })).into()
                                                )).await;
                                                pending_confirm = Some(PendingConfirm {
                                                    confirm_id: cid,
                                                    plan,
                                                    call_id: None,
                                                    expires_at: Instant::now() + CONFIRM_TIMEOUT,
                                                });
                                            } else {
                                                match executor::execute(&app, &device_id, &plan).await {
                                                    Ok(outcome) => {
                                                        if outcome.stopped_reason.as_deref() == Some("remote-user-takeover") {
                                                            let _ = socket.send(Message::Text(
                                                                encode_control("control.yielded", json!({"by": "remote-screen", "reason": "remote-user-takeover"})).into()
                                                            )).await;
                                                        }
                                                        let _ = socket.send(Message::Text(
                                                            encode_control("action.result", json!({
                                                                "planGenId": plan.plan_gen_id,
                                                                "ok": outcome.ok,
                                                                "summary": outcome.summary,
                                                                "stoppedReason": outcome.stopped_reason,
                                                            })).into()
                                                        )).await;
                                                    }
                                                    Err(err) => {
                                                        let _ = socket.send(Message::Text(
                                                            encode_control("action.result", json!({
                                                                "planGenId": plan.plan_gen_id,
                                                                "ok": false,
                                                                "summary": err.message,
                                                            })).into()
                                                        )).await;
                                                    }
                                                }
                                            }
                                        }
                                        Err(error) => {
                                            let _ = socket.send(Message::Text(
                                                encode_control("session.state", json!({
                                                    "state": "error",
                                                    "message": error.message,
                                                    "ttsGenId": tts_gen_id,
                                                })).into()
                                            )).await;
                                        }
                                    }
                                }
                                "speech.anchor" | "pts.heartbeat" => {}
                                _ => {}
                            }
                        }
                        Message::Close(_) => break,
                        _ => {}
                    }
                }
            }
        }

        if audio_bytes_acc > 0 {
            state.record_audio_bytes(audio_bytes_acc).await;
        }
        if let Some(up) = upstream.take() {
            let _ = up.tx.send(UpstreamCommand::Close);
        }
        let _ = executor::overlay_hide(&app).await;
        let _ = executor::tap_release(&app, &device_id).await;
        state.release_mic(&device_id).await;
    });

    builder.body(Body::empty()).unwrap_or_else(|_| {
        Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::empty())
            .unwrap()
    })
}

pub fn unavailable(ctx: &RequestCtx) -> Response<Body> {
    express::json(
        ctx,
        503,
        &json!({"ok":false,"error":"skydive_unavailable"}),
        &[],
    )
}
