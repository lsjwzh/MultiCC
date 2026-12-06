//! 无 Node 模式下的语音识别入口：
//! - `POST /api/voice/stt`：multipart 音频转发至 Whisper 兼容转写接口
//! - `WS /ws/voice`：双向桥接前端语音流与上游 FunASR WebSocket 服务

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use multicc_core::auth_runtime::Request as AuthRequest;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::ws_chat;
use crate::ws_machines::close_frame;

const MAX_STT_BODY_BYTES: usize = 25 * 1024 * 1024;
const STT_TIMEOUT: Duration = Duration::from_secs(60);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_FINAL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn claims_stt(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let mut parts = trimmed.split('/').filter(|s| !s.is_empty());
    matches!(
        (parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(a), Some(b), Some(c), None)
            if a.eq_ignore_ascii_case("api")
                && b.eq_ignore_ascii_case("voice")
                && c.eq_ignore_ascii_case("stt")
    )
}

pub fn claims_ws(path: &str) -> bool {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    trimmed.eq_ignore_ascii_case("/ws/voice")
}

fn config_non_empty(app: &App, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = app.voice_native.settings.effective_env(key) {
            return Some(value);
        }
    }
    None
}

fn multipart_boundary(content_type: &str) -> Option<String> {
    for part in content_type.split(';').skip(1) {
        let trimmed = part.trim();
        if let Some(rest) = trimmed
            .strip_prefix("boundary=")
            .or_else(|| trimmed.strip_prefix("BOUNDARY="))
        {
            let cleaned = rest.trim().trim_matches('"');
            if !cleaned.is_empty() {
                return Some(cleaned.to_string());
            }
        }
    }
    None
}

/// Inject missing form fields (`model`, optional `language`, `prompt`) before
/// the closing `--<boundary>--` marker of a `multipart/form-data` payload.
fn enrich_whisper_multipart(
    content_type: &str,
    body: &[u8],
    model: &str,
    language: Option<&str>,
    prompt: Option<&str>,
) -> Vec<u8> {
    let Some(boundary) = multipart_boundary(content_type) else {
        return body.to_vec();
    };
    let closing = format!("--{boundary}--");
    let Some(pos) = body
        .windows(closing.len())
        .rposition(|window| window == closing.as_bytes())
    else {
        return body.to_vec();
    };
    let head = &body[..pos];
    let has_field = |name: &str| {
        let needle = format!("name=\"{name}\"");
        head.windows(needle.len())
            .any(|window| window == needle.as_bytes())
    };
    let mut extras = Vec::new();
    let mut append_field = |name: &str, value: &str| {
        if !value.is_empty() && !has_field(name) {
            extras.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
    };
    append_field("model", model);
    if let Some(lang) = language {
        append_field("language", lang);
    }
    if let Some(prompt_text) = prompt {
        append_field("prompt", prompt_text);
    }
    if extras.is_empty() {
        return body.to_vec();
    }
    let mut out = Vec::with_capacity(body.len() + extras.len() + 2);
    out.extend_from_slice(head);
    if !head.ends_with(b"\r\n") {
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(&extras);
    out.extend_from_slice(&body[pos..]);
    out
}

async fn authorize_http(app: &App, ctx: &RequestCtx, peer: SocketAddr) -> Option<Response<Body>> {
    if !app.auth.has_local() {
        return Some(express::json(
            ctx,
            503,
            &json!({"error": "authentication runtime unavailable", "code": "AUTH_UNAVAILABLE"}),
            &[],
        ));
    }
    let snapshot = match app.auth.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(_) => {
            return Some(express::json(
                ctx,
                503,
                &json!({"error": "authentication runtime unavailable", "code": "AUTH_UNAVAILABLE"}),
                &[],
            ));
        }
    };
    if snapshot.shutting_down {
        return Some(express::json(
            ctx,
            503,
            &json!({"error": "server is shutting down", "code": "SERVER_SHUTTING_DOWN"}),
            &[("Retry-After", "1")],
        ));
    }
    app.gate(ctx, &peer.ip().to_string(), &snapshot).await
}

pub async fn handle_stt(app: Arc<App>, request: Request<Body>, peer: SocketAddr) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);

    if let Some(refusal) = authorize_http(&app, &ctx, peer).await {
        return refusal;
    }

    let Some(api_key) = config_non_empty(&app, &["WHISPER_API_KEY", "OPENROUTER_API_KEY"]) else {
        let readiness = multicc_core::voice_routes::readiness_body(
            &app.voice_native.readiness_facts(),
        )
        .unwrap_or_else(|| json!({"ready": false, "engine": Value::Null, "reason": "missing", "cloudConfigured": false}));
        return express::json(
            &ctx,
            503,
            &json!({
                "error": "语音识别未就绪（缺少 WHISPER_API_KEY）",
                "code": multicc_core::voice_routes::NOT_READY,
                "readiness": readiness,
            }),
            &[],
        );
    };

    let base_url = config_non_empty(&app, &["WHISPER_BASE_URL"])
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let model =
        config_non_empty(&app, &["WHISPER_MODEL"]).unwrap_or_else(|| "whisper-1".to_owned());
    let language = config_non_empty(&app, &["WHISPER_LANGUAGE"]);
    let prompt = config_non_empty(&app, &["WHISPER_PROMPT"]);
    let endpoint = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));

    let content_type = parts
        .headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_owned();

    let collected = match http_body_util::Limited::new(body, MAX_STT_BODY_BYTES)
        .collect()
        .await
    {
        Ok(data) => data.to_bytes(),
        Err(_) => {
            return express::json(
                &ctx,
                413,
                &json!({"error": "音频文件过大或读取失败", "code": "VOICE_PAYLOAD_TOO_LARGE"}),
                &[],
            );
        }
    };

    if collected.is_empty() {
        return express::json(
            &ctx,
            400,
            &json!({"error": "缺少音频数据", "code": "VOICE_EMPTY_AUDIO"}),
            &[],
        );
    }

    let mut client_builder = reqwest::Client::builder().timeout(STT_TIMEOUT);
    if is_loopback_url(&endpoint) {
        client_builder = client_builder.no_proxy();
    }
    let client = match client_builder.build() {
        Ok(client) => client,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("创建语音识别客户端失败: {error}"), "code": "VOICE_CLIENT_ERROR"}),
                &[],
            );
        }
    };

    let payload = enrich_whisper_multipart(
        &content_type,
        &collected,
        &model,
        language.as_deref(),
        prompt.as_deref(),
    );

    let upstream = match client
        .post(&endpoint)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", content_type)
        .body(payload)
        .send()
        .await
    {
        Ok(resp) => resp,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("语音识别上游不可达: {error}"), "code": "VOICE_UPSTREAM_ERROR"}),
                &[],
            );
        }
    };

    let status = upstream.status();
    let text_body = match upstream.text().await {
        Ok(text) => text,
        Err(error) => {
            return express::json(
                &ctx,
                502,
                &json!({"error": format!("读取语音识别结果失败: {error}"), "code": "VOICE_UPSTREAM_READ_ERROR"}),
                &[],
            );
        }
    };

    if !status.is_success() {
        let code = status.as_u16().clamp(400, 599);
        return express::json(
            &ctx,
            code,
            &json!({"error": text_body, "code": "VOICE_UPSTREAM_REJECTED"}),
            &[],
        );
    }

    let transcript = serde_json::from_str::<Value>(&text_body)
        .ok()
        .and_then(|val| val.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or(text_body);

    express::json(&ctx, 200, &json!({ "text": transcript }), &[])
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

fn query_ticket(request: &Request<Body>) -> Option<String> {
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "ticket")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

pub async fn handle_ws(
    app: Arc<App>,
    peer: SocketAddr,
    mut request: Request<Body>,
) -> Response<Body> {
    // 1. 先检查一次性 WS ticket 或常规 HTTP 鉴权（Bearer / X-Access-Token / Cookie / 本地）
    let mut authorized = false;
    if let Some(ticket) = query_ticket(&request) {
        if app.auth.has_local() {
            let reply = app
                .auth
                .request(AuthRequest::ConsumeTicket {
                    ticket,
                    path: request.uri().path().to_owned(),
                })
                .await;
            if matches!(
                reply,
                Ok(multicc_core::auth_runtime::Response::Redeemed { .. })
            ) {
                authorized = true;
            }
        }
    }
    if !authorized {
        let (parts, body) = request.into_parts();
        let ctx = RequestCtx::new(&parts);
        if let Some(refusal) = authorize_http(&app, &ctx, peer).await {
            return refusal;
        }
        request = Request::from_parts(parts, body);
    }

    let builder = match ws_chat::respond(&request) {
        Ok(builder) => builder,
        Err(response) => return *response,
    };

    let upgrade = hyper::upgrade::on(&mut request);
    tokio::spawn(async move {
        let Ok(io) = upgrade.await else { return };
        let _connected = app.ws_clients.enter();
        let ws = WebSocketStream::from_raw_socket(
            TokioIo::new(io),
            Role::Server,
            Some(ws_chat::config()),
        )
        .await;
        serve_voice_session(Arc::clone(&app), ws).await;
    });

    builder
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .body(Body::empty())
        .expect("voice websocket upgrade")
}

async fn serve_voice_session<S>(app: Arc<App>, mut client_ws: WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    while let Some(frame) = client_ws.next().await {
        let msg = match frame {
            Ok(msg) => msg,
            Err(_) => return,
        };
        match msg {
            Message::Text(text) => {
                let parsed: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match parsed.get("type").and_then(Value::as_str) {
                    Some("ping") => {
                        let _ = client_ws
                            .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                            .await;
                    }
                    Some("start") => {
                        let provider = parsed
                            .get("provider")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .or_else(|| config_non_empty(&app, &["ASR_PROVIDER"]))
                            .unwrap_or_else(|| "funasr".to_owned());
                        let lang = parsed
                            .get("lang")
                            .and_then(Value::as_str)
                            .unwrap_or("zh")
                            .to_owned();
                        if !run_stream_turn(&app, &mut client_ws, &provider, &lang).await {
                            return;
                        }
                    }
                    _ => {}
                }
            }
            Message::Ping(payload) => {
                let _ = client_ws.send(Message::Pong(payload)).await;
            }
            Message::Close(_) => {
                let _ = client_ws.close(None).await;
                return;
            }
            _ => {}
        }
    }
}

async fn run_stream_turn<S>(
    app: &App,
    client_ws: &mut WebSocketStream<S>,
    provider: &str,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let ws_url = config_non_empty(app, &["FUNASR_WS_URL", "ASR_WS_URL"])
        .unwrap_or_else(|| "ws://127.0.0.1:10095".to_owned());
    let mode = config_non_empty(app, &["FUNASR_MODE"]).unwrap_or_else(|| "2pass".to_owned());

    let connected = tokio::time::timeout(
        UPSTREAM_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(&ws_url),
    )
    .await;

    let (mut upstream_ws, _) = match connected {
        Ok(Ok(pair)) => pair,
        Ok(Err(error)) => {
            let msg = format!("语音上游连接失败 ({ws_url}): {error}");
            let _ = client_ws
                .send(Message::Text(
                    json!({"type": "error", "code": "asr_upstream_unreachable", "message": msg, "error": msg})
                        .to_string()
                        .into(),
                ))
                .await;
            return true;
        }
        Err(_) => {
            let msg = format!("语音上游连接超时 ({ws_url})");
            let _ = client_ws
                .send(Message::Text(
                    json!({"type": "error", "code": "asr_upstream_timeout", "message": msg, "error": msg})
                        .to_string()
                        .into(),
                ))
                .await;
            return true;
        }
    };

    // 发送标准 FunASR 启动控制帧
    let start_cfg = json!({
        "mode": mode,
        "chunk_size": [5, 10, 5],
        "wav_name": "multicc-voice",
        "is_speaking": true,
        "wav_format": "pcm",
        "audio_fs": 16000,
        "lang": lang,
    });
    if upstream_ws
        .send(Message::Text(start_cfg.to_string().into()))
        .await
        .is_err()
    {
        let msg = "语音上游初始化失败";
        let _ = client_ws
            .send(Message::Text(
                json!({"type": "error", "code": "asr_init_failed", "message": msg, "error": msg})
                    .to_string()
                    .into(),
            ))
            .await;
        return true;
    }

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": provider, "sampleRate": 16000})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut accumulated = String::new();

    loop {
        let timeout_fut = async {
            if let Some(deadline) = stop_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            _ = timeout_fut => {
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": accumulated}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping && upstream_ws.send(Message::Binary(pcm)).await.is_err() {
                            let msg = "语音上游写入失败";
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "error", "code": "asr_write_failed", "message": msg, "error": msg})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                            return true;
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        stop_deadline = Some(tokio::time::Instant::now() + STOP_FINAL_TIMEOUT);
                                        let _ = upstream_ws
                                            .send(Message::Text(
                                                json!({"is_speaking": false}).to_string().into(),
                                            ))
                                            .await;
                                    }
                                }
                                Some("cancel") => {
                                    let _ = upstream_ws.close(None).await;
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await;
                                    return true;
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            let _ = upstream_ws.close(None).await;
                            return false;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let _ = upstream_ws.close(None).await;
                        return false;
                    }
                    _ => {}
                }
            }
            upstream_frame = upstream_ws.next() => {
                match upstream_frame {
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            let piece = parsed
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            let is_final = parsed
                                .get("is_final")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            let mode = parsed
                                .get("mode")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !piece.is_empty() {
                                if is_final || mode.contains("offline") {
                                    accumulated = piece.to_owned();
                                } else {
                                    accumulated.push_str(piece);
                                }
                            }
                            if is_final {
                                let _ = client_ws
                                    .send(Message::Text(
                                        json!({"type": "done", "text": accumulated}).to_string().into(),
                                    ))
                                    .await;
                                let _ = upstream_ws.close(None).await;
                                return true;
                            } else if !piece.is_empty()
                                && client_ws
                                    .send(Message::Text(
                                        json!({"type": "partial", "text": accumulated}).to_string().into(),
                                    ))
                                    .await
                                    .is_err()
                            {
                                let _ = upstream_ws.close(None).await;
                                return false;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        if stopping {
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": accumulated}).to_string().into(),
                                ))
                                .await;
                        } else {
                            let _ = client_ws
                                .send(close_frame(1011, "voice upstream closed"))
                                .await;
                        }
                        return true;
                    }
                    Some(Err(_)) => {
                        if stopping {
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": accumulated}).to_string().into(),
                                ))
                                .await;
                        }
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enrich_whisper_multipart_injects_missing_fields_without_duplicating() {
        let ct = "multipart/form-data; boundary=----TestBoundary";
        let raw = concat!(
            "------TestBoundary\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"a.webm\"\r\n",
            "Content-Type: audio/webm\r\n\r\n",
            "FAKEAUDIO\r\n",
            "------TestBoundary--\r\n"
        );
        let enriched = enrich_whisper_multipart(
            ct,
            raw.as_bytes(),
            "whisper-large-v3-turbo",
            Some("zh"),
            Some("MultiCC"),
        );
        let text = String::from_utf8(enriched).unwrap();
        assert!(text.contains("name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n"));
        assert!(text.contains("name=\"language\"\r\n\r\nzh\r\n"));
        assert!(text.contains("name=\"prompt\"\r\n\r\nMultiCC\r\n"));
        assert!(text.ends_with("------TestBoundary--\r\n"));

        // Does not duplicate `model` if already present.
        let again = enrich_whisper_multipart(ct, text.as_bytes(), "whisper-1", Some("en"), None);
        let again_text = String::from_utf8(again).unwrap();
        assert_eq!(again_text.matches("name=\"model\"").count(), 1);
        assert_eq!(again_text.matches("name=\"language\"").count(), 1);
    }
}
