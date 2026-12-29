//! 无 Node 模式下的语音识别入口：
//! - `POST /api/voice/stt`：优先使用本地离线 SenseVoice（sherpa-onnx），失败或未就绪时回退至云端 Whisper
//! - `WS /ws/voice`：支持本地离线 SenseVoice（兜底/默认），以及云端 OpenAI Realtime / Volcano BigASR / FunASR / Whisper

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Method, Request, Response, StatusCode};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use hyper_util::rt::TokioIo;
use multicc_core::auth_runtime::Request as AuthRequest;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::app::express::{self, RequestCtx};
use crate::app::voice_native::local_asr::{trim_pcm16_silence, trim_pcm16_silence_with_stats};
use crate::app::App;
use crate::ws_chat;
use crate::ws_machines::{close_frame, Io};

const MAX_STT_BODY_BYTES: usize = 25 * 1024 * 1024;
const STT_TIMEOUT: Duration = Duration::from_secs(60);
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_FINAL_TIMEOUT: Duration = Duration::from_secs(10);
const CLOUD_STOP_FINAL_TIMEOUT: Duration = Duration::from_millis(2000);
const DEFAULT_OPENAI_REALTIME_URL: &str = "wss://api.openai.com/v1/realtime?intent=transcription";
const DEFAULT_OPENAI_REALTIME_MODEL: &str = "gpt-4o-transcribe";
const DEFAULT_OPENAI_SAMPLE_RATE: u32 = 24000;
const DEFAULT_VOLC_ASR_URL: &str = "wss://openspeech.bytedance.com/api/v3/sauc/bigmodel";
const DEFAULT_VOLC_RESOURCE_ID: &str = "volc.bigasr.sauc.duration";
const EARLY_PCM_MAX_SECONDS: usize = 5;
const EARLY_PCM_MIN_LIMIT_BYTES: usize = 160_000; // 5s @ 16kHz 16-bit mono
const EARLY_PCM_CHUNK_MS: usize = 200; // 6400B @ 16kHz, 9600B @ 24kHz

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

/// Extract uploaded audio payload (plus its declared mime, when present) from
/// a `multipart/form-data` request body. Falls back to the raw body when
/// `content_type` is not multipart.
fn extract_multipart_audio_part(content_type: &str, body: &[u8]) -> Option<(Vec<u8>, Option<String>)> {
    let Some(boundary) = multipart_boundary(content_type) else {
        return (!body.is_empty()).then(|| (body.to_vec(), Some(content_type.to_ascii_lowercase())));
    };
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut pos = 0usize;
    let mut fallback_part: Option<(Vec<u8>, Option<String>)> = None;

    while let Some(rel) = body[pos..]
        .windows(delim_bytes.len())
        .position(|w| w == delim_bytes)
    {
        let part_start = pos + rel + delim_bytes.len();
        if part_start + 2 > body.len() {
            break;
        }
        // Closing `--` boundary
        if &body[part_start..part_start + 2] == b"--" {
            break;
        }
        let header_start = if body[part_start..].starts_with(b"\r\n") {
            part_start + 2
        } else if body[part_start..].starts_with(b"\n") {
            part_start + 1
        } else {
            part_start
        };
        let next_delim = body[header_start..]
            .windows(delim_bytes.len())
            .position(|w| w == delim_bytes)
            .map(|p| header_start + p)
            .unwrap_or(body.len());

        let part = &body[header_start..next_delim];
        let sep_info = part
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4usize))
            .or_else(|| {
                part.windows(2)
                    .position(|w| w == b"\n\n")
                    .map(|p| (p, 2usize))
            });

        if let Some((hdr_end, sep_len)) = sep_info {
            let raw_headers = String::from_utf8_lossy(&part[..hdr_end]).to_string();
            let headers = raw_headers.to_ascii_lowercase();
            let part_mime = raw_headers.lines().find_map(|line| {
                let (name, value) = line.split_once(':')?;
                (name.trim().eq_ignore_ascii_case("content-type"))
                    .then(|| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            });
            let mut data = &part[hdr_end + sep_len..];
            if let Some(stripped) = data.strip_suffix(b"\r\n") {
                data = stripped;
            } else if let Some(stripped) = data.strip_suffix(b"\n") {
                data = stripped;
            }
            if !data.is_empty() {
                if headers.contains("name=\"file\"")
                    || headers.contains("name=\"audio\"")
                    || headers.contains("filename=")
                {
                    return Some((data.to_vec(), part_mime));
                }
                if fallback_part.is_none() && headers.contains("content-type: audio/") {
                    fallback_part = Some((data.to_vec(), part_mime));
                }
            }
        }
        pos = next_delim;
    }
    fallback_part
}

fn extract_multipart_audio_bytes(content_type: &str, body: &[u8]) -> Option<Vec<u8>> {
    extract_multipart_audio_part(content_type, body).map(|(bytes, _)| bytes)
}

pub async fn handle_stt(app: Arc<App>, request: Request<Body>, peer: SocketAddr) -> Response<Body> {
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);

    if let Some(refusal) = authorize_http(&app, &ctx, peer).await {
        return refusal;
    }

    // Fast-fail before reading up to 25 MB of audio when neither local nor cloud ASR is ready.
    let local_ready = app
        .voice_native
        .local_asr
        .is_available(&app.voice_native.settings, &app.voice_native.asr_installer);
    let cloud_api_key = config_non_empty(&app, &["WHISPER_API_KEY", "OPENROUTER_API_KEY"]);
    let asr_setting = app
        .voice_native
        .settings
        .effective_env("ASR_PROVIDER")
        .map(|value| value.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let codex_ready = crate::app::voice_native::codex_transcribe::is_ready(
        &app.voice_native.settings,
        &app.data_root,
        &app.home_dir,
    );
    let prefer_codex = asr_setting == "codex"
        || ((asr_setting.is_empty() || asr_setting == "auto") && codex_ready);
    if !local_ready && cloud_api_key.is_none() && !prefer_codex && !codex_ready {
        let readiness = multicc_core::voice_routes::readiness_body(
            &app.voice_native.readiness_facts(),
        )
        .unwrap_or_else(|| json!({"ready": false, "engine": Value::Null, "reason": "missing", "cloudConfigured": false}));
        return express::json(
            &ctx,
            503,
            &json!({
                "error": "本地 ASR 未就绪，且 WHISPER_API_KEY 或 OPENROUTER_API_KEY 未设置",
                "code": multicc_core::voice_routes::NOT_READY,
                "readiness": readiness,
            }),
            &[],
        );
    }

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

    // 0. Codex official-account transcription: explicit `codex` or auto when a
    // logged-in official account is available (replaces local dictation). An
    // upstream that does not implement /transcribe reports an explicit error.
    if prefer_codex {
        use crate::app::voice_native::codex_transcribe;
        let (audio_bytes, part_mime) = extract_multipart_audio_part(&content_type, &collected)
            .unwrap_or_else(|| (collected.to_vec(), Some(content_type.clone())));
        let mime = part_mime
            .as_deref()
            .map(str::trim)
            .filter(|value| value.to_ascii_lowercase().starts_with("audio/"))
            .map(str::to_owned)
            .or_else(|| {
                codex_transcribe::detect_audio_mime(&audio_bytes).map(str::to_owned)
            });
        let Some(mime) = mime else {
            return express::json(
                &ctx,
                400,
                &json!({
                    "error": "不支持的音频格式，支持 wav / mp3 / m4a / webm / ogg",
                    "code": "codex_transcribe_unsupported_audio",
                }),
                &[],
            );
        };
        let t0 = std::time::Instant::now();
        let target = match codex_transcribe::prepare(&app).await {
            Ok(target) => target,
            Err(err) => {
                return express::json(
                    &ctx,
                    err.status,
                    &json!({"error": err.message, "code": err.code}),
                    &[],
                );
            }
        };
        return match codex_transcribe::transcribe_target_audio(&target, &mime, &audio_bytes).await
        {
            Ok(text) => express::json(
                &ctx,
                200,
                &json!({
                    "text": text,
                    "duration_ms": t0.elapsed().as_millis() as u64,
                    "engine": "codex",
                }),
                &[],
            ),
            Err(err) => express::json(
                &ctx,
                err.status,
                &json!({"error": err.message, "code": err.code}),
                &[],
            ),
        };
    }

    // 1. Prefer in-process local offline SenseVoice ASR when installed and enabled.
    if local_ready {
        if let Some(audio_bytes) = extract_multipart_audio_bytes(&content_type, &collected) {
            let local_asr = Arc::clone(&app.voice_native.local_asr);
            let settings = Arc::clone(&app.voice_native.settings);
            let installer = Arc::clone(&app.voice_native.asr_installer);
            let local_res = tokio::task::spawn_blocking(move || {
                local_asr.transcribe_audio_bytes_blocking(&audio_bytes, &settings, &installer)
            })
            .await;
            match local_res {
                Ok(Ok(res)) => {
                    return express::json(
                        &ctx,
                        200,
                        &json!({
                            "text": res.text,
                            "duration_ms": res.total_ms,
                            "engine": "local",
                        }),
                        &[],
                    );
                }
                Ok(Err(err)) => {
                    eprintln!("[multicc/stt] Local ASR failed, falling back to cloud: {err}");
                }
                Err(join_err) => {
                    eprintln!("[multicc/stt] Local ASR task join error: {join_err}");
                }
            }
        }
    }

    // 2. Fallback to cloud Whisper-compatible endpoint when configured.
    let Some(api_key) = cloud_api_key else {
        let readiness = multicc_core::voice_routes::readiness_body(
            &app.voice_native.readiness_facts(),
        )
        .unwrap_or_else(|| json!({"ready": false, "engine": Value::Null, "reason": "missing", "cloudConfigured": false}));
        return express::json(
            &ctx,
            503,
            &json!({
                "error": "本地 ASR 未就绪，且 WHISPER_API_KEY 或 OPENROUTER_API_KEY 未设置",
                "code": multicc_core::voice_routes::NOT_READY,
                "readiness": readiness,
            }),
            &[],
        );
    };

    let t0 = std::time::Instant::now();
    let base_url = config_non_empty(&app, &["WHISPER_BASE_URL"])
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let model =
        config_non_empty(&app, &["WHISPER_MODEL"]).unwrap_or_else(|| "whisper-1".to_owned());
    let language = config_non_empty(&app, &["WHISPER_LANGUAGE"]);
    let prompt = config_non_empty(&app, &["WHISPER_PROMPT"]);
    let endpoint = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));

    let client = match build_whisper_http_client(&app, &endpoint).await {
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

    express::json(
        &ctx,
        200,
        &json!({
            "text": transcript,
            "duration_ms": t0.elapsed().as_millis() as u64,
            "engine": "cloud",
        }),
        &[],
    )
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

async fn build_whisper_http_client(app: &App, endpoint: &str) -> Result<reqwest::Client, String> {
    static WHISPER_CLIENTS: std::sync::LazyLock<
        std::sync::Mutex<std::collections::HashMap<String, reqwest::Client>>,
    > = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

    let loopback = is_loopback_url(endpoint);
    let proxy_opt = if loopback {
        None
    } else if let Ok(parsed) = url::Url::parse(endpoint) {
        app.outbound
            .proxy_for_url(&parsed)
            .await
            .ok()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
    } else {
        None
    };
    let key = if loopback {
        "loopback".to_string()
    } else if let Some(ref p) = proxy_opt {
        format!("proxy:{p}")
    } else {
        "system".to_string()
    };
    if let Some(found) = WHISPER_CLIENTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(found);
    }
    let mut builder = reqwest::Client::builder()
        .timeout(STT_TIMEOUT)
        .user_agent("multicc-gateway/1.0");
    if loopback {
        builder = builder.no_proxy();
    } else if let Some(ref trimmed) = proxy_opt {
        if let Ok(proxy) = reqwest::Proxy::all(trimmed) {
            builder = builder.proxy(proxy);
        }
    }
    let built = builder.build().map_err(|e| e.to_string())?;
    let mut cache = WHISPER_CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= 16 {
        cache.clear();
    }
    Ok(cache.entry(key).or_insert(built).clone())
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AsrProvider {
    Codex,
    Local,
    OpenAi,
    Volcano,
    FunAsr,
    Whisper,
}

fn select_auto_provider(
    has_codex: bool,
    has_local: bool,
    has_openai: bool,
    has_volcano: bool,
    has_funasr: bool,
    has_whisper: bool,
) -> Option<AsrProvider> {
    if has_codex {
        Some(AsrProvider::Codex)
    } else if has_local {
        Some(AsrProvider::Local)
    } else if has_openai {
        Some(AsrProvider::OpenAi)
    } else if has_volcano {
        Some(AsrProvider::Volcano)
    } else if has_funasr {
        Some(AsrProvider::FunAsr)
    } else if has_whisper {
        Some(AsrProvider::Whisper)
    } else {
        None
    }
}

fn resolve_asr_provider(
    app: &App,
    requested: &str,
) -> Result<AsrProvider, (&'static str, &'static str)> {
    let has_local = app
        .voice_native
        .local_asr
        .is_available(&app.voice_native.settings, &app.voice_native.asr_installer);
    let has_codex = crate::app::voice_native::codex_transcribe::is_ready(
        &app.voice_native.settings,
        &app.data_root,
        &app.home_dir,
    );
    match requested.trim().to_ascii_lowercase().as_str() {
        "codex" => Ok(AsrProvider::Codex),
        "local" => {
            if has_local {
                Ok(AsrProvider::Local)
            } else {
                Err((
                    "local_asr_unavailable",
                    "本地离线 ASR 未就绪（模型文件未下载或未找到 sherpa-onnx 原生库）",
                ))
            }
        }
        "openai" => Ok(AsrProvider::OpenAi),
        "volcano" => Ok(AsrProvider::Volcano),
        "funasr" => Ok(AsrProvider::FunAsr),
        "whisper" => Ok(AsrProvider::Whisper),
        "" | "auto" => {
            let has_openai = config_non_empty(app, &["OPENAI_REALTIME_API_KEY"]).is_some();
            let has_volcano = config_non_empty(app, &["VOLC_ASR_APP_ID"]).is_some()
                && config_non_empty(app, &["VOLC_ASR_ACCESS_TOKEN"]).is_some();
            let has_funasr = config_non_empty(app, &["FUNASR_WS_URL", "ASR_WS_URL"]).is_some();
            let has_whisper =
                config_non_empty(app, &["WHISPER_API_KEY", "OPENROUTER_API_KEY"]).is_some();
            select_auto_provider(
                has_codex,
                has_local,
                has_openai,
                has_volcano,
                has_funasr,
                has_whisper,
            )
            .ok_or((
                "voice_not_ready",
                "语音识别未就绪：本地模型未安装，也没有配置云端识别（请下载离线模型、登录 Codex 官方账号，或配置 Whisper / OpenAI Realtime / 火山引擎 / FunASR）",
            ))
        }
        _ => Err((
            "asr_provider_unsupported",
            "不支持的语音识别提供方，可选：auto / codex / local / whisper / openai / volcano / funasr",
        )),
    }
}

fn align_pcm16(pending: &mut Option<u8>, chunk: &[u8]) -> Vec<u8> {
    let mut combined = Vec::with_capacity(chunk.len() + usize::from(pending.is_some()));
    if let Some(byte) = pending.take() {
        combined.push(byte);
    }
    combined.extend_from_slice(chunk);
    if combined.len() & 1 == 1 {
        *pending = combined.pop();
    }
    combined
}

fn env_proxy_for_url(target_url: &str) -> Option<String> {
    if is_loopback_url(target_url) {
        return None;
    }
    let parsed = url::Url::parse(target_url).ok()?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if let Ok(no_proxy) = std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy")) {
        for entry in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let clean = entry.trim_start_matches('.').to_ascii_lowercase();
            if entry == "*" || host == clean || host.ends_with(&format!(".{clean}")) {
                return None;
            }
        }
    }
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

async fn open_tcp_possibly_proxied(
    host: &str,
    port: u16,
    target_url: &str,
) -> Result<TcpStream, String> {
    if let Some(proxy_raw) = env_proxy_for_url(target_url) {
        if let Ok(proxy_url) = url::Url::parse(&proxy_raw) {
            if matches!(proxy_url.scheme(), "http" | "https") {
                if let Some(proxy_host) = proxy_url.host_str() {
                    let proxy_port = proxy_url.port_or_known_default().unwrap_or(8080);
                    let mut stream = tokio::time::timeout(
                        UPSTREAM_CONNECT_TIMEOUT,
                        TcpStream::connect((proxy_host.trim_matches(['[', ']']), proxy_port)),
                    )
                    .await
                    .map_err(|_| format!("代理连接超时 ({proxy_host}:{proxy_port})"))?
                    .map_err(|e| format!("代理连接失败 ({proxy_host}:{proxy_port}): {e}"))?;

                    let authority = format!("{host}:{port}");
                    let mut connect_req = format!(
                        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
                    );
                    if !proxy_url.username().is_empty() {
                        let creds = format!(
                            "{}:{}",
                            proxy_url.username(),
                            proxy_url.password().unwrap_or("")
                        );
                        connect_req.push_str(&format!(
                            "Proxy-Authorization: Basic {}\r\n",
                            STANDARD.encode(creds.as_bytes())
                        ));
                    }
                    connect_req.push_str("\r\n");
                    stream
                        .write_all(connect_req.as_bytes())
                        .await
                        .map_err(|e| format!("代理 CONNECT 写入失败: {e}"))?;

                    let mut buf = Vec::with_capacity(512);
                    let mut byte = [0u8; 1];
                    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 8192 {
                        let n =
                            tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, stream.read(&mut byte))
                                .await
                                .map_err(|_| "代理 CONNECT 响应超时".to_owned())?
                                .map_err(|e| format!("代理 CONNECT 读取失败: {e}"))?;
                        if n == 0 {
                            return Err("代理在 CONNECT 握手期间关闭连接".to_owned());
                        }
                        buf.push(byte[0]);
                    }
                    let head = String::from_utf8_lossy(&buf);
                    let status = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .and_then(|code| code.parse::<u16>().ok())
                        .unwrap_or(0);
                    if status != 200 {
                        return Err(format!("代理 CONNECT 被拒绝（HTTP {status}）"));
                    }
                    return Ok(stream);
                }
            }
        }
    }

    tokio::time::timeout(
        UPSTREAM_CONNECT_TIMEOUT,
        TcpStream::connect((host.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| format!("连接超时 ({host}:{port})"))?
    .map_err(|e| format!("连接失败 ({host}:{port}): {e}"))
}

async fn dial_upstream_ws(
    url_str: &str,
    headers: &[(&str, &str)],
) -> Result<WebSocketStream<Box<dyn Io>>, (&'static str, String)> {
    let parsed = url::Url::parse(url_str).map_err(|e| {
        (
            "asr_invalid_url",
            format!("语音上游地址无效 ({url_str}): {e}"),
        )
    })?;
    let tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => {
            return Err(("asr_invalid_url", format!("不支持的语音上游协议: {other}")));
        }
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| {
            (
                "asr_invalid_url",
                format!("语音上游地址缺少主机名 ({url_str})"),
            )
        })?
        .to_owned();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });

    let tcp = open_tcp_possibly_proxied(&host, port, url_str)
        .await
        .map_err(|msg| {
            let code = if msg.contains("超时") {
                "asr_upstream_timeout"
            } else {
                "asr_upstream_unreachable"
            };
            (code, format!("语音上游连接失败 ({url_str}): {msg}"))
        })?;
    let _ = tcp.set_nodelay(true);

    let io: Box<dyn Io> = if tls {
        let tls_stream = tokio::time::timeout(
            UPSTREAM_CONNECT_TIMEOUT,
            crate::ws_tls::connect(tcp, host.trim_matches(['[', ']'])),
        )
        .await
        .map_err(|_| {
            (
                "asr_upstream_timeout",
                format!("语音上游 TLS 握手超时 ({url_str})"),
            )
        })?
        .map_err(|reason| {
            (
                "asr_upstream_unreachable",
                format!("语音上游 TLS 握手失败 ({url_str}): {reason}"),
            )
        })?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    let mut req = parsed.as_str().into_client_request().map_err(|e| {
        (
            "asr_invalid_url",
            format!("构造语音上游 WebSocket 请求失败: {e}"),
        )
    })?;
    for (name, value) in headers {
        let hn = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| ("asr_invalid_header", format!("无效请求头 {name}: {e}")))?;
        let hv = HeaderValue::from_str(value)
            .map_err(|e| ("asr_invalid_header", format!("无效请求头值 {name}: {e}")))?;
        req.headers_mut().insert(hn, hv);
    }

    let (ws, _) = tokio::time::timeout(
        UPSTREAM_CONNECT_TIMEOUT,
        tokio_tungstenite::client_async_with_config(req, io, Some(ws_chat::config())),
    )
    .await
    .map_err(|_| {
        (
            "asr_upstream_timeout",
            format!("语音上游握手超时 ({url_str})"),
        )
    })?
    .map_err(|e| {
        (
            "asr_upstream_unreachable",
            format!("语音上游握手失败 ({url_str}): {e}"),
        )
    })?;

    Ok(ws)
}

fn validate_ws_url(url_str: &str) -> Result<(), (&'static str, String)> {
    let parsed = url::Url::parse(url_str).map_err(|e| {
        (
            "asr_invalid_url",
            format!("语音上游地址无效 ({url_str}): {e}"),
        )
    })?;
    match parsed.scheme() {
        "wss" | "ws" => {}
        other => {
            return Err(("asr_invalid_url", format!("不支持的语音上游协议: {other}")));
        }
    }
    if parsed.host_str().is_none() {
        return Err((
            "asr_invalid_url",
            format!("语音上游地址缺少主机名 ({url_str})"),
        ));
    }
    Ok(())
}

fn early_pcm_limit_bytes(sample_rate: u32) -> usize {
    let rate = if sample_rate == 0 {
        16_000
    } else {
        sample_rate as usize
    };
    let by_rate = rate.saturating_mul(2).saturating_mul(EARLY_PCM_MAX_SECONDS);
    by_rate.max(EARLY_PCM_MIN_LIMIT_BYTES) & !1
}

fn early_pcm_chunk_bytes(sample_rate: u32) -> usize {
    let rate = if sample_rate == 0 {
        16_000
    } else {
        sample_rate as usize
    };
    let chunk = rate.saturating_mul(2).saturating_mul(EARLY_PCM_CHUNK_MS) / 1000;
    (chunk & !1).max(2)
}

struct EarlyAudioBuffer {
    buf: Vec<u8>,
    pending_byte: Option<u8>,
    max_bytes: usize,
}

impl EarlyAudioBuffer {
    fn new(sample_rate: u32) -> Self {
        Self {
            buf: Vec::new(),
            pending_byte: None,
            max_bytes: early_pcm_limit_bytes(sample_rate),
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        let aligned = align_pcm16(&mut self.pending_byte, chunk);
        if aligned.is_empty() {
            return;
        }
        self.buf.extend_from_slice(&aligned);
        if self.buf.len() > self.max_bytes {
            let excess = (self.buf.len() - self.max_bytes + 1) & !1;
            let drain = excess.min(self.buf.len());
            self.buf.drain(..drain);
        }
    }

    fn clear_pending_byte(&mut self) {
        self.pending_byte = None;
    }

    fn into_parts(self) -> (Vec<u8>, Option<u8>) {
        (self.buf, self.pending_byte)
    }
}

enum EarlyDialOutcome {
    Ready {
        upstream_ws: Box<WebSocketStream<Box<dyn Io>>>,
        early_pcm: Vec<u8>,
        pending_byte: Option<u8>,
        early_stop: bool,
    },
    TurnEndedKeepAlive,
    ClientClosed,
}

async fn dial_and_init_while_buffering<S, F>(
    client_ws: &mut WebSocketStream<S>,
    sample_rate: u32,
    dial_and_init: F,
) -> EarlyDialOutcome
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    F: std::future::Future<Output = Result<WebSocketStream<Box<dyn Io>>, (&'static str, String)>>,
{
    let mut buffer = EarlyAudioBuffer::new(sample_rate);
    let mut early_stop = false;
    let mut dial_fut = std::pin::pin!(dial_and_init);

    loop {
        tokio::select! {
            res = &mut dial_fut => {
                match res {
                    Ok(upstream_ws) => {
                        let (early_pcm, pending_byte) = buffer.into_parts();
                        return EarlyDialOutcome::Ready {
                            upstream_ws: Box::new(upstream_ws),
                            early_pcm,
                            pending_byte: if early_stop { None } else { pending_byte },
                            early_stop,
                        };
                    }
                    Err((code, msg)) => {
                        return if send_ws_error(client_ws, code, &msg).await {
                            EarlyDialOutcome::TurnEndedKeepAlive
                        } else {
                            EarlyDialOutcome::ClientClosed
                        };
                    }
                }
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !early_stop {
                            buffer.push(&pcm);
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    early_stop = true;
                                    buffer.clear_pending_byte();
                                }
                                Some("cancel") => {
                                    let ok = client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                    return if ok {
                                        EarlyDialOutcome::TurnEndedKeepAlive
                                    } else {
                                        EarlyDialOutcome::ClientClosed
                                    };
                                }
                                Some("ping")
                                    if client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await
                                        .is_err() =>
                                {
                                    return EarlyDialOutcome::ClientClosed;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            return EarlyDialOutcome::ClientClosed;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        return EarlyDialOutcome::ClientClosed;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn send_ws_error<S>(client_ws: &mut WebSocketStream<S>, code: &str, msg: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    client_ws
        .send(Message::Text(
            json!({"type": "error", "code": code, "message": msg, "error": msg})
                .to_string()
                .into(),
        ))
        .await
        .is_ok()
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
                        if client_ws
                            .send(Message::Text(json!({"type": "pong"}).to_string().into()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some("warmup") => {
                        crate::ws_tls::warmup();
                        let available = app.voice_native.local_asr.is_available(
                            &app.voice_native.settings,
                            &app.voice_native.asr_installer,
                        );
                        if available {
                            let local_asr = Arc::clone(&app.voice_native.local_asr);
                            let settings = Arc::clone(&app.voice_native.settings);
                            let installer = Arc::clone(&app.voice_native.asr_installer);
                            tokio::task::spawn_blocking(move || {
                                local_asr.warmup_blocking(&settings, &installer);
                            });
                        }
                        if client_ws
                            .send(Message::Text(
                                json!({"type": "warmed", "ready": available})
                                    .to_string()
                                    .into(),
                            ))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                    Some("start") => {
                        let requested = parsed
                            .get("provider")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("auto"))
                            .map(str::to_owned)
                            .or_else(|| config_non_empty(&app, &["ASR_PROVIDER"]))
                            .unwrap_or_else(|| "auto".to_owned());
                        let lang = parsed
                            .get("lang")
                            .and_then(Value::as_str)
                            .unwrap_or("zh")
                            .to_owned();
                        let provider = match resolve_asr_provider(&app, &requested) {
                            Ok(p) => p,
                            Err((code, msg)) => {
                                if !send_ws_error(&mut client_ws, code, msg).await {
                                    return;
                                }
                                continue;
                            }
                        };
                        let keep_going = match provider {
                            AsrProvider::Codex => {
                                run_codex_turn(&app, &mut client_ws, &lang).await
                            }
                            AsrProvider::Local => run_local_turn(&app, &mut client_ws, &lang).await,
                            AsrProvider::OpenAi => {
                                run_openai_turn(&app, &mut client_ws, &lang).await
                            }
                            AsrProvider::Volcano => {
                                run_volcano_turn(&app, &mut client_ws, &lang).await
                            }
                            AsrProvider::FunAsr => {
                                run_funasr_turn(&app, &mut client_ws, &lang).await
                            }
                            AsrProvider::Whisper => {
                                run_whisper_turn(&app, &mut client_ws, &lang).await
                            }
                        };
                        if !keep_going {
                            return;
                        }
                    }
                    _ => {}
                }
            }
            Message::Binary(_) => {
                // Ignore harmless trailing audio frames arriving between turns.
            }
            Message::Ping(payload) => {
                if client_ws.send(Message::Pong(payload)).await.is_err() {
                    return;
                }
            }
            Message::Close(_) => {
                let _ = client_ws.close(None).await;
                return;
            }
            _ => {}
        }
    }
}

mod cloud_asr;
mod local_asr;
use cloud_asr::*;
use local_asr::*;

#[cfg(test)]
mod tests;
