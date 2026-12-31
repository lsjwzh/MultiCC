use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

fn build_ws_url(model: &str) -> String {
    let base = std::env::var("MULTICC_SKYDIVE_DASHSCOPE_URL")
        .unwrap_or_else(|_| "wss://dashscope.aliyuncs.com/api-ws/v1/realtime".into());
    if base.contains("model=") {
        base
    } else if base.contains('?') {
        format!("{base}&model={model}")
    } else {
        format!("{base}?model={model}")
    }
}

pub async fn probe(model: &str, key: &str) -> Result<u64, &'static str> {
    if key.trim().is_empty() {
        return Err("missing_key");
    }
    let model = if model.trim().is_empty() {
        "qwen3-omni-flash-realtime"
    } else {
        model.trim()
    };
    let url = build_ws_url(model);
    let mut request = url.into_client_request().map_err(|_| "upstream_error")?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", key.trim())
            .parse()
            .map_err(|_| "invalid_key")?,
    );
    let started = std::time::Instant::now();
    let (mut ws, _) = tokio::time::timeout(
        Duration::from_secs(4),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| "network_timeout")?
    .map_err(|err| classify_ws_err(&err.to_string()))?;
    let _ = ws.close(None).await;
    Ok(started.elapsed().as_millis() as u64)
}

fn classify_ws_err(msg: &str) -> &'static str {
    let low = msg.to_ascii_lowercase();
    if low.contains("401") || low.contains("403") || low.contains("unauthorized") {
        "invalid_key"
    } else if low.contains("429") || low.contains("quota") {
        "quota_exceeded"
    } else if low.contains("404") || low.contains("model") {
        "model_not_enabled"
    } else {
        "upstream_error"
    }
}

#[derive(Debug)]
pub enum UpstreamCommand {
    AppendAudio(Vec<u8>),
    AppendImageJpeg(String),
    UserText(String),
    ToolOutput { call_id: String, output: String },
    CancelResponse,
    Close,
}

#[derive(Debug)]
pub enum UpstreamEvent {
    ReplyStarted,
    AudioDelta(Vec<u8>),
    ReplyDone,
    UserTranscript(String),
    AssistantTranscript(String),
    UserSpeechStarted,
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    Error(String),
    Closed,
}

pub struct RealtimeUpstream {
    pub tx: mpsc::UnboundedSender<UpstreamCommand>,
}

impl RealtimeUpstream {
    pub async fn connect(
        model: &str,
        voice: &str,
        key: &str,
    ) -> Result<(Self, mpsc::UnboundedReceiver<UpstreamEvent>), String> {
        let model = if model.trim().is_empty() {
            "qwen3-omni-flash-realtime"
        } else {
            model.trim()
        };
        let voice = if voice.trim().is_empty() {
            "Cherry"
        } else {
            voice.trim()
        };
        let url = build_ws_url(model);
        let mut request = url.into_client_request().map_err(|e| e.to_string())?;
        request.headers_mut().insert(
            "Authorization",
            format!("Bearer {}", key.trim())
                .parse()
                .map_err(|_| "无效的 API Key 格式".to_owned())?,
        );
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(6),
            tokio_tungstenite::connect_async(request),
        )
        .await
        .map_err(|_| "连接百炼 Realtime 超时".to_owned())?
        .map_err(|e| format!("百炼 Realtime 握手失败：{e}"))?;

        let (mut sink, mut stream) = ws.split();
        let session_update = json!({
            "event_id": format!("evt_init_{}", crate::app::now_ms()),
            "type": "session.update",
            "session": {
                "modalities": ["text", "audio"],
                "voice": voice,
                "input_audio_format": "pcm16",
                "output_audio_format": "pcm16",
                "turn_detection": {
                    "type": "server_vad",
                    "threshold": 0.5,
                    "silence_duration_ms": 500
                },
                "instructions": "你是 MultiCC Skydive 桌面实时语音共驾助手。用简短自然的中文边回应用户边调用 cua_act 操作当前电脑界面。绝不要报像素坐标，而是输出界面上可见的控件语义描述（例如 target='文件传输助手' 或 target='搜索框'）。涉及删除、支付、转账或向真实联系人正式发送敏感内容时将 high_risk 设为 true。",
                "tools": [
                    {
                        "type": "function",
                        "name": "cua_act",
                        "description": "在当前电脑桌面上执行语义化 GUI 动作（自动经本地无障碍树、原生 OCR 与视觉定位解析坐标）",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["click", "double_click", "right_click", "type", "press", "scroll", "open_app"]
                                },
                                "target": {
                                    "type": "string",
                                    "description": "目标元素或应用的语义名称，如 '文件传输助手'、'发送'、'搜索框'、'微信'"
                                },
                                "value": {
                                    "type": "string",
                                    "description": "type 要输入的文字、press 的快捷键（如 cmd+k / enter）或 scroll 方向（up/down）"
                                },
                                "high_risk": {
                                    "type": "boolean",
                                    "description": "删除、付款、转账等不可逆高危操作设为 true"
                                }
                            },
                            "required": ["action"]
                        }
                    }
                ]
            }
        });
        sink.send(Message::Text(session_update.to_string().into()))
            .await
            .map_err(|e| format!("发送 session.update 失败：{e}"))?;

        let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<UpstreamCommand>();
        let (evt_tx, evt_rx) = mpsc::unbounded_channel::<UpstreamEvent>();

        tokio::spawn(async move {
            let b64 = base64::engine::general_purpose::STANDARD;
            while let Some(cmd) = cmd_rx.recv().await {
                let payload = match cmd {
                    UpstreamCommand::AppendAudio(pcm) => json!({
                        "type": "input_audio_buffer.append",
                        "audio": b64.encode(&pcm),
                    }),
                    UpstreamCommand::AppendImageJpeg(jpeg_b64) => json!({
                        "type": "input_image_buffer.append",
                        "image": jpeg_b64,
                    }),
                    UpstreamCommand::UserText(text) => {
                        let create = json!({
                            "type": "conversation.item.create",
                            "item": {
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_text", "text": text}]
                            }
                        });
                        if sink
                            .send(Message::Text(create.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        json!({"type": "response.create"})
                    }
                    UpstreamCommand::ToolOutput { call_id, output } => {
                        let create = json!({
                            "type": "conversation.item.create",
                            "item": {
                                "type": "function_call_output",
                                "call_id": call_id,
                                "output": output,
                            }
                        });
                        if sink
                            .send(Message::Text(create.to_string().into()))
                            .await
                            .is_err()
                        {
                            break;
                        }
                        json!({"type": "response.create"})
                    }
                    UpstreamCommand::CancelResponse => json!({"type": "response.cancel"}),
                    UpstreamCommand::Close => {
                        let _ = sink.close().await;
                        break;
                    }
                };
                if sink
                    .send(Message::Text(payload.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });

        tokio::spawn(async move {
            let b64 = base64::engine::general_purpose::STANDARD;
            let mut assistant_buf = String::new();
            while let Some(Ok(msg)) = stream.next().await {
                let Message::Text(raw) = msg else {
                    if matches!(msg, Message::Close(_)) {
                        break;
                    }
                    continue;
                };
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let Some(kind) = val.get("type").and_then(Value::as_str) else {
                    continue;
                };
                match kind {
                    "response.created" => {
                        assistant_buf.clear();
                        let _ = evt_tx.send(UpstreamEvent::ReplyStarted);
                    }
                    "response.audio.delta" => {
                        if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                            if let Ok(pcm) = b64.decode(delta) {
                                if !pcm.is_empty() {
                                    let _ = evt_tx.send(UpstreamEvent::AudioDelta(pcm));
                                }
                            }
                        }
                    }
                    "response.audio_transcript.delta" | "response.text.delta" => {
                        if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                            assistant_buf.push_str(delta);
                            let _ = evt_tx
                                .send(UpstreamEvent::AssistantTranscript(assistant_buf.clone()));
                        }
                    }
                    "response.audio_transcript.done" | "response.text.done" => {
                        if let Some(full) = val
                            .get("transcript")
                            .or_else(|| val.get("text"))
                            .and_then(Value::as_str)
                        {
                            if !full.is_empty() {
                                let _ = evt_tx
                                    .send(UpstreamEvent::AssistantTranscript(full.to_owned()));
                            }
                        }
                    }
                    "conversation.item.input_audio_transcription.completed" => {
                        if let Some(t) = val.get("transcript").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                let _ =
                                    evt_tx.send(UpstreamEvent::UserTranscript(t.trim().to_owned()));
                            }
                        }
                    }
                    "input_audio_buffer.speech_started" => {
                        let _ = evt_tx.send(UpstreamEvent::UserSpeechStarted);
                    }
                    "response.function_call_arguments.done" => {
                        let call_id = val
                            .get("call_id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let name = val
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("cua_act")
                            .to_owned();
                        let args_raw = val.get("arguments").and_then(Value::as_str).unwrap_or("{}");
                        let arguments =
                            serde_json::from_str::<Value>(args_raw).unwrap_or_else(|_| json!({}));
                        let _ = evt_tx.send(UpstreamEvent::ToolCall {
                            call_id,
                            name,
                            arguments,
                        });
                    }
                    "response.done" => {
                        let _ = evt_tx.send(UpstreamEvent::ReplyDone);
                    }
                    "error" => {
                        let message = val
                            .pointer("/error/message")
                            .or_else(|| val.get("message"))
                            .and_then(Value::as_str)
                            .unwrap_or("上游 Realtime 返回错误")
                            .to_owned();
                        let _ = evt_tx.send(UpstreamEvent::Error(message));
                    }
                    _ => {}
                }
            }
            let _ = evt_tx.send(UpstreamEvent::Closed);
        });

        Ok((Self { tx: cmd_tx }, evt_rx))
    }
}
