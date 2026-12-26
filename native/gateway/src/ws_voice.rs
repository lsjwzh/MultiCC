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

/// Extract uploaded audio payload from a `multipart/form-data` request body
/// (falls back to the raw body when `content_type` is not multipart).
fn extract_multipart_audio_bytes(content_type: &str, body: &[u8]) -> Option<Vec<u8>> {
    let Some(boundary) = multipart_boundary(content_type) else {
        return (!body.is_empty()).then(|| body.to_vec());
    };
    let delim = format!("--{boundary}");
    let delim_bytes = delim.as_bytes();
    let mut pos = 0usize;
    let mut fallback_part: Option<Vec<u8>> = None;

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
            let headers = String::from_utf8_lossy(&part[..hdr_end]).to_ascii_lowercase();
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
                    return Some(data.to_vec());
                }
                if fallback_part.is_none() && headers.contains("content-type: audio/") {
                    fallback_part = Some(data.to_vec());
                }
            }
        }
        pos = next_delim;
    }
    fallback_part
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
    if !local_ready && cloud_api_key.is_none() {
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
    Local,
    OpenAi,
    Volcano,
    FunAsr,
    Whisper,
}

fn select_auto_provider(
    has_local: bool,
    has_openai: bool,
    has_volcano: bool,
    has_funasr: bool,
    has_whisper: bool,
) -> Option<AsrProvider> {
    if has_local {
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
    match requested.trim().to_ascii_lowercase().as_str() {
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
            select_auto_provider(has_local, has_openai, has_volcano, has_funasr, has_whisper)
                .ok_or((
                    "voice_not_ready",
                    "语音识别未就绪：本地模型未安装，也没有配置云端识别（请下载离线模型或配置 Whisper / OpenAI Realtime / 火山引擎 / FunASR）",
                ))
        }
        _ => Err((
            "asr_provider_unsupported",
            "不支持的语音识别提供方，可选：auto / local / whisper / openai / volcano / funasr",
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

async fn run_openai_turn<S>(app: &App, client_ws: &mut WebSocketStream<S>, lang: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(api_key) = config_non_empty(app, &["OPENAI_REALTIME_API_KEY"]) else {
        return send_ws_error(
            client_ws,
            "openai_realtime_not_configured",
            "OPENAI_REALTIME_API_KEY 未配置",
        )
        .await;
    };
    let ws_url = config_non_empty(app, &["OPENAI_REALTIME_URL"])
        .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_URL.to_owned());
    let model = config_non_empty(app, &["OPENAI_REALTIME_MODEL"])
        .unwrap_or_else(|| DEFAULT_OPENAI_REALTIME_MODEL.to_owned());
    let sample_rate = config_non_empty(app, &["OPENAI_REALTIME_SAMPLE_RATE"])
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|r| *r >= 8000 && *r <= 48000)
        .unwrap_or(DEFAULT_OPENAI_SAMPLE_RATE);

    run_openai_turn_with_config(client_ws, &ws_url, &api_key, &model, sample_rate, lang).await
}

async fn run_openai_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    api_key: &str,
    model: &str,
    sample_rate: u32,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    let mut transcription = json!({ "model": model });
    let lang_trimmed = lang.trim();
    if !lang_trimmed.is_empty() && !lang_trimmed.eq_ignore_ascii_case("auto") {
        transcription["language"] = json!(lang_trimmed);
    }
    let update_type = if ws_url.contains("intent=transcription") {
        "transcription_session.update"
    } else {
        "session.update"
    };
    let session_update_text = json!({
        "type": update_type,
        "session": {
            "input_audio_format": "pcm16",
            "input_audio_transcription": transcription,
            "turn_detection": { "type": "server_vad", "silence_duration_ms": 500 },
        },
    })
    .to_string();

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "openai", "sampleRate": sample_rate})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let auth_header = format!("Bearer {api_key}");
    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, sample_rate, async {
            let mut ws = dial_upstream_ws(
                ws_url,
                &[
                    ("Authorization", auth_header.as_str()),
                    ("OpenAI-Beta", "realtime=v1"),
                ],
            )
            .await?;
            if ws
                .send(Message::Text(session_update_text.into()))
                .await
                .is_err()
            {
                let _ = ws.close(None).await;
                return Err((
                    "asr_init_failed",
                    "OpenAI Realtime 会话初始化失败".to_owned(),
                ));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(sample_rate);
    for chunk in early_pcm.chunks(chunk_size) {
        let b64 = multicc_core::voice_asr::base64(chunk);
        let append = json!({
            "type": "input_audio_buffer.append",
            "audio": b64,
        });
        if upstream_ws
            .send(Message::Text(append.to_string().into()))
            .await
            .is_err()
        {
            let _ = upstream_ws.close(None).await;
            return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut aggregate = String::new();
    let mut partial = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
        let _ = upstream_ws
            .send(Message::Text(
                json!({"type": "input_audio_buffer.commit"})
                    .to_string()
                    .into(),
            ))
            .await;
    }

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
                let final_text = if partial.is_empty() {
                    aggregate
                } else {
                    format!("{aggregate}{partial}")
                };
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": final_text}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty() {
                                let b64 = multicc_core::voice_asr::base64(&aligned);
                                let append = json!({
                                    "type": "input_audio_buffer.append",
                                    "audio": b64,
                                });
                                if upstream_ws
                                    .send(Message::Text(append.to_string().into()))
                                    .await
                                    .is_err()
                                {
                                    let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                    return true;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
                                        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
                                        let _ = upstream_ws
                                            .send(Message::Text(
                                                json!({"type": "input_audio_buffer.commit"})
                                                    .to_string()
                                                    .into(),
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
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("conversation.item.input_audio_transcription.delta") => {
                                    if let Some(delta) = parsed.get("delta").and_then(Value::as_str) {
                                        if !delta.is_empty() {
                                            partial.push_str(delta);
                                            let full = format!("{aggregate}{partial}");
                                            if client_ws
                                                .send(Message::Text(
                                                    json!({"type": "partial", "text": full})
                                                        .to_string()
                                                        .into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                let _ = upstream_ws.close(None).await;
                                                return false;
                                            }
                                        }
                                    }
                                }
                                Some("conversation.item.input_audio_transcription.completed") => {
                                    if let Some(transcript) =
                                        parsed.get("transcript").and_then(Value::as_str)
                                    {
                                        if !transcript.is_empty() {
                                            aggregate.push_str(transcript);
                                            partial.clear();
                                            if client_ws
                                                .send(Message::Text(
                                                    json!({"type": "final", "text": aggregate})
                                                        .to_string()
                                                        .into(),
                                                ))
                                                .await
                                                .is_err()
                                            {
                                                let _ = upstream_ws.close(None).await;
                                                return false;
                                            }
                                        }
                                    }
                                    if stopping {
                                        let _ = client_ws
                                            .send(Message::Text(
                                                json!({"type": "done", "text": aggregate})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await;
                                        let _ = upstream_ws.close(None).await;
                                        return true;
                                    }
                                }
                                Some("error") => {
                                    let msg = parsed
                                        .get("error")
                                        .and_then(|e| e.get("message"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("OpenAI realtime error");
                                    let _ = send_ws_error(client_ws, "openai_realtime_error", msg).await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let final_text = if partial.is_empty() {
                            aggregate
                        } else {
                            format!("{aggregate}{partial}")
                        };
                        let _ = client_ws
                            .send(Message::Text(
                                json!({"type": "done", "text": final_text}).to_string().into(),
                            ))
                            .await;
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn run_volcano_turn<S>(app: &App, client_ws: &mut WebSocketStream<S>, lang: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(app_id) = config_non_empty(app, &["VOLC_ASR_APP_ID"]) else {
        return send_ws_error(
            client_ws,
            "volcano_asr_not_configured",
            "火山 VOLC_ASR_APP_ID 未配置",
        )
        .await;
    };
    let Some(access_token) = config_non_empty(app, &["VOLC_ASR_ACCESS_TOKEN"]) else {
        return send_ws_error(
            client_ws,
            "volcano_asr_not_configured",
            "火山 VOLC_ASR_ACCESS_TOKEN 未配置",
        )
        .await;
    };
    let ws_url =
        config_non_empty(app, &["VOLC_ASR_URL"]).unwrap_or_else(|| DEFAULT_VOLC_ASR_URL.to_owned());
    let resource_id = config_non_empty(app, &["VOLC_ASR_RESOURCE_ID"])
        .unwrap_or_else(|| DEFAULT_VOLC_RESOURCE_ID.to_owned());
    let connect_id = format!("mc_{}", crate::app::now_ms());

    run_volcano_turn_with_config(
        client_ws,
        &ws_url,
        &app_id,
        &access_token,
        &resource_id,
        &connect_id,
        lang,
    )
    .await
}

async fn run_volcano_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    app_id: &str,
    access_token: &str,
    resource_id: &str,
    connect_id: &str,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    let mut req_obj = json!({
        "model_name": "bigmodel",
        "enable_itn": true,
        "enable_punc": true,
        "result_type": "single",
    });
    let lang_trimmed = lang.trim();
    if !lang_trimmed.is_empty() && !lang_trimmed.eq_ignore_ascii_case("auto") {
        req_obj["language"] = json!(lang_trimmed);
    }
    let init_cfg = json!({
        "user": { "uid": "multicc" },
        "audio": { "format": "pcm", "rate": 16000, "bits": 16, "channel": 1 },
        "request": req_obj,
    });

    let mut seq: i32 = 1;
    let init_frame = match multicc_core::voice_asr::frame(
        0x1,
        0x1,
        true,
        Some(seq),
        init_cfg.to_string().as_bytes(),
    ) {
        Ok(bytes) => bytes,
        Err(_) => {
            return send_ws_error(client_ws, "asr_init_failed", "火山引擎初始化帧编码失败").await;
        }
    };
    seq += 1;

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "volcano", "sampleRate": 16000})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, 16_000, async {
            let mut ws = dial_upstream_ws(
                ws_url,
                &[
                    ("X-Api-App-Key", app_id),
                    ("X-Api-Access-Key", access_token),
                    ("X-Api-Resource-Id", resource_id),
                    ("X-Api-Connect-Id", connect_id),
                ],
            )
            .await?;
            if ws.send(Message::Binary(init_frame.into())).await.is_err() {
                let _ = ws.close(None).await;
                return Err(("asr_init_failed", "火山引擎语音上游初始化失败".to_owned()));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(16_000);
    for chunk in early_pcm.chunks(chunk_size) {
        if let Ok(encoded) = multicc_core::voice_asr::frame(0x2, 0x1, false, Some(seq), chunk) {
            seq += 1;
            if upstream_ws
                .send(Message::Binary(encoded.into()))
                .await
                .is_err()
            {
                let _ = upstream_ws.close(None).await;
                return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
            }
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut aggregate = String::new();
    let mut partial = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
        if let Ok(last_frame) = multicc_core::voice_asr::frame(0x2, 0x3, false, Some(-seq), &[]) {
            seq += 1;
            let _ = upstream_ws.send(Message::Binary(last_frame.into())).await;
        }
    }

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
                let final_text = if partial.is_empty() {
                    aggregate
                } else {
                    format!("{aggregate}{partial}")
                };
                let _ = client_ws
                    .send(Message::Text(
                        json!({"type": "done", "text": final_text}).to_string().into(),
                    ))
                    .await;
                let _ = upstream_ws.close(None).await;
                return true;
            }
            client_frame = client_ws.next() => {
                match client_frame {
                    Some(Ok(Message::Binary(pcm))) => {
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty() {
                                if let Ok(encoded) = multicc_core::voice_asr::frame(
                                    0x2,
                                    0x1,
                                    false,
                                    Some(seq),
                                    &aligned,
                                ) {
                                    seq += 1;
                                    if upstream_ws
                                        .send(Message::Binary(encoded.into()))
                                        .await
                                        .is_err()
                                    {
                                        let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                        return true;
                                    }
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
                                        stop_deadline = Some(tokio::time::Instant::now() + CLOUD_STOP_FINAL_TIMEOUT);
                                        if let Ok(last_frame) = multicc_core::voice_asr::frame(
                                            0x2,
                                            0x3,
                                            false,
                                            Some(-seq),
                                            &[],
                                        ) {
                                            seq += 1;
                                            let _ = upstream_ws
                                                .send(Message::Binary(last_frame.into()))
                                                .await;
                                        }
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
                    Some(Ok(Message::Binary(bytes))) => {
                        let Some((kind, resp_seq, payload)) =
                            multicc_core::voice_asr::response(&bytes)
                        else {
                            continue;
                        };
                        let Ok(parsed) = serde_json::from_slice::<Value>(&payload) else {
                            continue;
                        };
                        if kind == 0x0f {
                            let msg = parsed
                                .get("error")
                                .and_then(Value::as_str)
                                .or_else(|| parsed.get("message").and_then(Value::as_str))
                                .unwrap_or("volcano asr error");
                            let _ = send_ws_error(client_ws, "volcano_asr_error", msg).await;
                            continue;
                        }
                        let result = &parsed["result"];
                        let text = result.get("text").and_then(Value::as_str).unwrap_or_default();
                        let definite = result
                            .get("definite")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if !text.is_empty() {
                            if definite || resp_seq < 0 {
                                aggregate.push_str(text);
                                partial.clear();
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "final", "text": aggregate})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
                            } else {
                                partial = text.to_owned();
                                let full = format!("{aggregate}{partial}");
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "partial", "text": full})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
                            }
                        }
                        if resp_seq < 0 && stopping {
                            let final_text = if partial.is_empty() {
                                aggregate
                            } else {
                                format!("{aggregate}{partial}")
                            };
                            let _ = client_ws
                                .send(Message::Text(
                                    json!({"type": "done", "text": final_text}).to_string().into(),
                                ))
                                .await;
                            let _ = upstream_ws.close(None).await;
                            return true;
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = upstream_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        let final_text = if partial.is_empty() {
                            aggregate
                        } else {
                            format!("{aggregate}{partial}")
                        };
                        let _ = client_ws
                            .send(Message::Text(
                                json!({"type": "done", "text": final_text}).to_string().into(),
                            ))
                            .await;
                        return true;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn run_funasr_turn<S>(app: &App, client_ws: &mut WebSocketStream<S>, lang: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let ws_url = config_non_empty(app, &["FUNASR_WS_URL", "ASR_WS_URL"])
        .unwrap_or_else(|| "ws://127.0.0.1:10095".to_owned());
    let mode = config_non_empty(app, &["FUNASR_MODE"]).unwrap_or_else(|| "2pass".to_owned());

    run_funasr_turn_with_config(client_ws, &ws_url, &mode, lang).await
}

async fn run_funasr_turn_with_config<S>(
    client_ws: &mut WebSocketStream<S>,
    ws_url: &str,
    mode: &str,
    lang: &str,
) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if let Err((code, msg)) = validate_ws_url(ws_url) {
        return send_ws_error(client_ws, code, &msg).await;
    }

    // 预构造标准 FunASR 启动控制帧
    let start_cfg_text = json!({
        "mode": mode,
        "chunk_size": [5, 10, 5],
        "wav_name": "multicc-voice",
        "is_speaking": true,
        "wav_format": "pcm",
        "audio_fs": 16000,
        "lang": lang,
    })
    .to_string();

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "funasr", "sampleRate": 16000})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let (mut upstream_ws, early_pcm, mut pending_byte, early_stop) =
        match dial_and_init_while_buffering(client_ws, 16_000, async {
            let mut ws = dial_upstream_ws(ws_url, &[]).await?;
            if ws.send(Message::Text(start_cfg_text.into())).await.is_err() {
                let _ = ws.close(None).await;
                return Err(("asr_init_failed", "语音上游初始化失败".to_owned()));
            }
            Ok(ws)
        })
        .await
        {
            EarlyDialOutcome::Ready {
                upstream_ws,
                early_pcm,
                pending_byte,
                early_stop,
            } => (*upstream_ws, early_pcm, pending_byte, early_stop),
            EarlyDialOutcome::TurnEndedKeepAlive => return true,
            EarlyDialOutcome::ClientClosed => return false,
        };

    let chunk_size = early_pcm_chunk_bytes(16_000);
    for chunk in early_pcm.chunks(chunk_size) {
        if upstream_ws
            .send(Message::Binary(chunk.to_vec().into()))
            .await
            .is_err()
        {
            let _ = upstream_ws.close(None).await;
            return send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
        }
    }

    let mut stopping = false;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut accumulated = String::new();

    if early_stop {
        stopping = true;
        pending_byte = None;
        stop_deadline = Some(tokio::time::Instant::now() + STOP_FINAL_TIMEOUT);
        let _ = upstream_ws
            .send(Message::Text(
                json!({"is_speaking": false}).to_string().into(),
            ))
            .await;
    }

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
                        if !stopping {
                            let aligned = align_pcm16(&mut pending_byte, &pcm);
                            if !aligned.is_empty()
                                && upstream_ws.send(Message::Binary(aligned.into())).await.is_err()
                            {
                                let _ = send_ws_error(client_ws, "asr_write_failed", "语音上游写入失败").await;
                                return true;
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    if !stopping {
                                        stopping = true;
                                        pending_byte = None;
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
                            } else if !piece.is_empty() {
                                let msg_type = if mode.contains("offline") {
                                    "final"
                                } else {
                                    "partial"
                                };
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": msg_type, "text": accumulated}).to_string().into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    let _ = upstream_ws.close(None).await;
                                    return false;
                                }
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

const WHISPER_WS_SAMPLE_RATE: u32 = 16_000;
const WHISPER_WS_MAX_PCM_BYTES: usize = 10 * 1024 * 1024;
const WHISPER_WS_PARTIAL_INTERVAL_MS: u64 = 1500;
const WHISPER_WS_MIN_NEW_BYTES: usize = 12_800; // 0.4s @ 16kHz 16-bit mono
const WHISPER_WS_PAUSE_MS: u64 = 450;

fn pcm16_to_wav(sample_rate: u32, pcm: &[u8]) -> Vec<u8> {
    let data_len = pcm.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + pcm.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm);
    wav
}

fn pcm16_has_speech(pcm: &[u8]) -> bool {
    if pcm.len() < 2 {
        return false;
    }
    let mut sum_sq: u64 = 0;
    let mut peak: i32 = 0;
    let mut count: u64 = 0;
    for pair in pcm.as_chunks::<2>().0 {
        let sample = i16::from_le_bytes([pair[0], pair[1]]) as i32;
        let abs = sample.abs();
        if abs > peak {
            peak = abs;
        }
        sum_sq = sum_sq.saturating_add((abs as u64) * (abs as u64));
        count += 1;
    }
    if count == 0 {
        return false;
    }
    let rms = ((sum_sq / count) as f64).sqrt();
    peak >= 350 || rms >= 120.0
}

fn build_wav_multipart(
    wav: &[u8],
    model: &str,
    language: Option<&str>,
    prompt: Option<&str>,
) -> (String, Vec<u8>) {
    let boundary = "----MultiCCVoiceWhisperBoundary7f9a";
    let mut body = Vec::with_capacity(wav.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"voice.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav);
    body.extend_from_slice(b"\r\n");
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    if let Some(lang) = language.map(str::trim).filter(|s| !s.is_empty()) {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang}\r\n"
            )
            .as_bytes(),
        );
    }
    if let Some(prompt_text) = prompt.map(str::trim).filter(|s| !s.is_empty()) {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\n{prompt_text}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

async fn transcribe_pcm_whisper(
    client: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    language: Option<String>,
    prompt: Option<String>,
    pcm: Vec<u8>,
) -> Result<String, String> {
    let trimmed = trim_pcm16_silence(&pcm, WHISPER_WS_SAMPLE_RATE);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let wav = pcm16_to_wav(WHISPER_WS_SAMPLE_RATE, trimmed);
    let (content_type, body) =
        build_wav_multipart(&wav, &model, language.as_deref(), prompt.as_deref());
    let resp = client
        .post(&endpoint)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|e| format!("语音识别上游不可达: {e}"))?;
    let status = resp.status();
    let text_body = resp
        .text()
        .await
        .map_err(|e| format!("读取语音识别结果失败: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "语音识别上游返回 HTTP {}: {}",
            status.as_u16(),
            text_body
        ));
    }
    let transcript = serde_json::from_str::<Value>(&text_body)
        .ok()
        .and_then(|val| val.get("text").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or(text_body);
    Ok(transcript.trim().to_owned())
}

/// Whisper-over-WS: buffers 16kHz PCM16, runs live partial transcription while
/// speaking + silence-pause finalization + final transcription on `stop`.
async fn run_whisper_turn<S>(app: &App, client_ws: &mut WebSocketStream<S>, lang: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(api_key) = config_non_empty(app, &["WHISPER_API_KEY", "OPENROUTER_API_KEY"]) else {
        return send_ws_error(
            client_ws,
            "voice_not_ready",
            "语音识别未就绪（缺少 WHISPER_API_KEY）",
        )
        .await;
    };
    let base_url = config_non_empty(app, &["WHISPER_BASE_URL"])
        .unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
    let endpoint = format!("{}/audio/transcriptions", base_url.trim_end_matches('/'));
    let model = config_non_empty(app, &["WHISPER_MODEL"]).unwrap_or_else(|| "whisper-1".to_owned());
    let language = config_non_empty(app, &["WHISPER_LANGUAGE"]).or_else(|| {
        let trimmed = lang.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    });
    let prompt = config_non_empty(app, &["WHISPER_PROMPT"]);

    let client = match build_whisper_http_client(app, &endpoint).await {
        Ok(c) => c,
        Err(err) => {
            return send_ws_error(
                client_ws,
                "voice_client_error",
                &format!("创建语音识别客户端失败: {err}"),
            )
            .await;
        }
    };

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "whisper", "sampleRate": WHISPER_WS_SAMPLE_RATE})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut pending_byte: Option<u8> = None;
    let mut pcm_buf: Vec<u8> = Vec::new();
    let mut has_speech = false;
    let mut last_transcribed_len: usize = 0;
    let mut last_text = String::new();
    let mut silent_ms: u64 = 0;
    let mut speech_since_last_pause = false;

    type WhisperTask = (usize, bool, tokio::task::JoinHandle<Result<String, String>>);
    let mut inflight: Option<WhisperTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_dispatch_at = tokio::time::Instant::now();

    loop {
        tokio::select! {
            result = async {
                (&mut inflight.as_mut().expect("guarded by if").2).await
            }, if inflight.is_some() => {
                let (snap_len, is_pause_final, _) = inflight.take().expect("guarded by if");
                if let Ok(Ok(text)) = result {
                    last_transcribed_len = snap_len;
                    if !text.is_empty() {
                        last_text = text.clone();
                        let kind = if is_pause_final { "final" } else { "partial" };
                        if client_ws
                            .send(Message::Text(
                                json!({"type": kind, "text": text}).to_string().into(),
                            ))
                            .await
                            .is_err()
                        {
                            return false;
                        }
                    }
                }
            }
            _ = tick.tick() => {
                // Launch periodic partial or silence-pause final transcription.
                if inflight.is_none() && has_speech && pcm_buf.len() > last_transcribed_len {
                    let new_bytes = pcm_buf.len() - last_transcribed_len;
                    let pause_ready = speech_since_last_pause && silent_ms >= WHISPER_WS_PAUSE_MS;
                    let periodic_ready = new_bytes >= WHISPER_WS_MIN_NEW_BYTES
                        && last_dispatch_at.elapsed() >= Duration::from_millis(WHISPER_WS_PARTIAL_INTERVAL_MS);
                    if pause_ready || periodic_ready {
                        if pause_ready {
                            speech_since_last_pause = false;
                        }
                        last_dispatch_at = tokio::time::Instant::now();
                        let snap = pcm_buf.clone();
                        let snap_len = snap.len();
                        let task = tokio::spawn(transcribe_pcm_whisper(
                            client.clone(),
                            endpoint.clone(),
                            api_key.clone(),
                            model.clone(),
                            language.clone(),
                            prompt.clone(),
                            snap,
                        ));
                        inflight = Some((snap_len, pause_ready, task));
                    }
                }
            }
            frame = client_ws.next() => {
                match frame {
                    Some(Ok(Message::Binary(raw))) => {
                        let aligned = align_pcm16(&mut pending_byte, &raw);
                        if !aligned.is_empty() {
                            let chunk_ms = (aligned.len() as u64) * 1000 / ((WHISPER_WS_SAMPLE_RATE as u64) * 2);
                            if pcm16_has_speech(&aligned) {
                                has_speech = true;
                                speech_since_last_pause = true;
                                silent_ms = 0;
                            } else if has_speech {
                                silent_ms = silent_ms.saturating_add(chunk_ms.max(20));
                            }
                            if pcm_buf.len().saturating_add(aligned.len()) <= WHISPER_WS_MAX_PCM_BYTES {
                                pcm_buf.extend_from_slice(&aligned);
                            }
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    // Wait briefly if an inflight request already covers all audio.
                                    if let Some((snap_len, _, handle)) = inflight.take() {
                                        if snap_len == pcm_buf.len() {
                                            if let Ok(Ok(t)) = handle.await {
                                                last_transcribed_len = snap_len;
                                                if !t.is_empty() {
                                                    last_text = t;
                                                }
                                            }
                                        } else {
                                            handle.abort();
                                        }
                                    }
                                    if has_speech && pcm_buf.len() > last_transcribed_len {
                                        match transcribe_pcm_whisper(
                                            client.clone(),
                                            endpoint.clone(),
                                            api_key.clone(),
                                            model.clone(),
                                            language.clone(),
                                            prompt.clone(),
                                            pcm_buf,
                                        )
                                        .await
                                        {
                                            Ok(t) => {
                                                if !t.is_empty() {
                                                    last_text = t;
                                                }
                                            }
                                            Err(err) if last_text.is_empty() => {
                                                return send_ws_error(
                                                    client_ws,
                                                    "whisper_upstream_error",
                                                    &err,
                                                )
                                                .await;
                                            }
                                            Err(_) => {}
                                        }
                                    }
                                    if !last_text.is_empty()
                                        && client_ws
                                            .send(Message::Text(
                                                json!({"type": "final", "text": last_text})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await
                                            .is_err()
                                    {
                                        return false;
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": last_text})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("cancel") => {
                                    if let Some((_, _, handle)) = inflight.take() {
                                        handle.abort();
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("ping") => {
                                    let _ = client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await;
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        let _ = client_ws.send(Message::Pong(payload)).await;
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        if let Some((_, _, handle)) = inflight.take() {
                            handle.abort();
                        }
                        return false;
                    }
                    _ => {}
                }
            }
        }
    }
}

const LOCAL_WS_SAMPLE_RATE: u32 = 16_000;
const LOCAL_WS_TICK_MS: u64 = 80;
const LOCAL_WS_PARTIAL_INTERVAL_MS: u64 = 700;
const LOCAL_WS_MIN_NEW_BYTES: usize = 9_600; // 0.3s @ 16kHz 16-bit mono
const LOCAL_WS_PAUSE_MS: u64 = 450;
const LOCAL_WS_PREROLL_BYTES: usize = 3_200; // 100ms @ 16kHz 16-bit mono
const LOCAL_WS_MAX_SEGMENT_BYTES: usize = 28 * 32_000; // 28s safety cap (< SenseVoice 30s window)
const SHORT_FOREIGN_HALLUCINATION_MAX_VOICED_MS: u64 = 350;

type LocalTask = (usize, bool, tokio::task::JoinHandle<Result<String, String>>);

fn should_dispatch_local_partial(
    segment_len: usize,
    last_partial_len: usize,
    segment_emitted_partial: bool,
    elapsed_since_dispatch: Duration,
) -> bool {
    if segment_len < LOCAL_WS_MIN_NEW_BYTES {
        return false;
    }
    let new_bytes = segment_len.saturating_sub(last_partial_len);
    if new_bytes < LOCAL_WS_MIN_NEW_BYTES {
        return false;
    }
    if !segment_emitted_partial {
        return true;
    }
    elapsed_since_dispatch >= Duration::from_millis(LOCAL_WS_PARTIAL_INTERVAL_MS)
}

fn is_kana_or_hangul(c: char) -> bool {
    matches!(
        c,
        '\u{3040}'..='\u{30FF}' // Hiragana & Katakana
            | '\u{31F0}'..='\u{31FF}' // Katakana Phonetic Extensions
            | '\u{FF65}'..='\u{FF9F}' // Halfwidth Katakana
            | '\u{AC00}'..='\u{D7AF}' // Hangul Syllables
            | '\u{1100}'..='\u{11FF}' // Hangul Jamo
            | '\u{3130}'..='\u{318F}' // Hangul Compatibility Jamo
    )
}

fn is_hallucination_ignorable_punct(c: char) -> bool {
    c.is_whitespace()
        || c.is_ascii_punctuation()
        || matches!(
            c,
            '。' | '，'
                | '！'
                | '？'
                | '、'
                | '；'
                | '：'
                | '「'
                | '」'
                | '『'
                | '』'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '…'
                | '—'
                | '·'
                | '～'
        )
}

/// Strip isolated short Japanese kana / Korean Hangul phantom hallucinations
/// (e.g. `いよ。`, `あ。`, `아.`) produced by SenseVoice `language="auto"` on
/// brief trailing breaths (< 350ms voiced audio) when the client requested `zh`.
/// Leaves Chinese, English, longer utterances, and non-`zh` clients untouched.
fn filter_short_foreign_hallucination(text: &str, voiced_ms: u64, client_lang: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() || voiced_ms >= SHORT_FOREIGN_HALLUCINATION_MAX_VOICED_MS {
        return trimmed.to_owned();
    }
    let lang = client_lang.trim().to_ascii_lowercase();
    let is_zh = lang == "zh" || lang.starts_with("zh-") || lang.starts_with("zh_");
    if !is_zh {
        return trimmed.to_owned();
    }
    let core: Vec<char> = trimmed
        .chars()
        .filter(|c| !is_hallucination_ignorable_punct(*c))
        .collect();
    if !core.is_empty() && core.len() <= 3 && core.iter().all(|c| is_kana_or_hangul(*c)) {
        return String::new();
    }
    trimmed.to_owned()
}

fn join_transcript_segments(base: &str, addition: &str) -> String {
    let left = base.trim();
    let right = addition.trim();
    if left.is_empty() {
        return right.to_owned();
    }
    if right.is_empty() {
        return left.to_owned();
    }
    let needs_space = left
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && right
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric());
    if needs_space {
        format!("{left} {right}")
    } else {
        format!("{left}{right}")
    }
}

fn spawn_local_transcribe_task(
    app: &App,
    pcm: &[u8],
    client_lang: &str,
) -> Option<tokio::task::JoinHandle<Result<String, String>>> {
    let (trimmed, voiced_ms) = trim_pcm16_silence_with_stats(pcm, LOCAL_WS_SAMPLE_RATE);
    if trimmed.is_empty() {
        return None;
    }
    let owned = trimmed.to_vec();
    let lang = client_lang.to_owned();
    let local_asr = Arc::clone(&app.voice_native.local_asr);
    let settings = Arc::clone(&app.voice_native.settings);
    let installer = Arc::clone(&app.voice_native.asr_installer);
    Some(tokio::task::spawn_blocking(move || {
        local_asr
            .transcribe_pcm16_trimmed_blocking(&owned, LOCAL_WS_SAMPLE_RATE, &settings, &installer)
            .map(|r| filter_short_foreign_hallucination(&r.text, voiced_ms, &lang))
    }))
}

async fn transcribe_pcm_local(
    app: &App,
    pcm: Vec<u8>,
    client_lang: &str,
) -> Result<String, String> {
    let Some(task) = spawn_local_transcribe_task(app, &pcm, client_lang) else {
        return Ok(String::new());
    };
    task.await.map_err(|e| format!("本地 ASR 线程异常: {e}"))?
}

#[allow(clippy::too_many_arguments)]
fn try_dispatch_local_task(
    app: &App,
    lang: &str,
    inflight: &mut Option<LocalTask>,
    segment_has_speech: &mut bool,
    segment_buf: &mut Vec<u8>,
    preroll_buf: &mut Vec<u8>,
    speech_since_pause: &mut bool,
    silent_ms: &mut u64,
    last_partial_len: &mut usize,
    segment_emitted_partial: &mut bool,
    current_partial: &mut String,
    last_dispatch_at: &mut tokio::time::Instant,
) {
    if inflight.is_some() || !*segment_has_speech || segment_buf.is_empty() {
        return;
    }
    let force_commit = segment_buf.len() >= LOCAL_WS_MAX_SEGMENT_BYTES;
    let pause_commit = *speech_since_pause && *silent_ms >= LOCAL_WS_PAUSE_MS;

    if pause_commit || force_commit {
        let snap = std::mem::take(segment_buf);
        let snap_len = snap.len();
        preroll_buf.clear();
        *segment_has_speech = false;
        *speech_since_pause = false;
        *silent_ms = 0;
        *last_partial_len = 0;
        *segment_emitted_partial = false;
        *last_dispatch_at = tokio::time::Instant::now();
        if let Some(task) = spawn_local_transcribe_task(app, &snap, lang) {
            *inflight = Some((snap_len, true, task));
        } else {
            current_partial.clear();
        }
    } else if should_dispatch_local_partial(
        segment_buf.len(),
        *last_partial_len,
        *segment_emitted_partial,
        last_dispatch_at.elapsed(),
    ) {
        let snap_len = segment_buf.len();
        *last_dispatch_at = tokio::time::Instant::now();
        if let Some(task) = spawn_local_transcribe_task(app, segment_buf, lang) {
            *inflight = Some((snap_len, false, task));
        } else {
            *last_partial_len = snap_len;
        }
    }
}

/// In-process local offline SenseVoice ASR over WebSocket:
/// streams 16kHz PCM16, emits immediate first partial + ~700ms live `partial`
/// updates while speaking, commits segments on 450ms silence pauses (`final`),
/// and flushes immediately on `stop` (~50-100ms latency, zero network hop).
async fn run_local_turn<S>(app: &App, client_ws: &mut WebSocketStream<S>, lang: &str) -> bool
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    if !app
        .voice_native
        .local_asr
        .is_available(&app.voice_native.settings, &app.voice_native.asr_installer)
    {
        return send_ws_error(
            client_ws,
            "local_asr_unavailable",
            "本地离线 ASR 未就绪（模型文件未下载或未找到 sherpa-onnx 原生库）",
        )
        .await;
    }

    if client_ws
        .send(Message::Text(
            json!({"type": "ready", "provider": "local", "sampleRate": LOCAL_WS_SAMPLE_RATE})
                .to_string()
                .into(),
        ))
        .await
        .is_err()
    {
        return false;
    }

    let mut pending_byte: Option<u8> = None;
    let mut preroll_buf: Vec<u8> = Vec::new();
    let mut segment_buf: Vec<u8> = Vec::new();
    let mut segment_has_speech = false;
    let mut segment_emitted_partial = false;
    let mut last_partial_len: usize = 0;
    let mut committed_text = String::new();
    let mut current_partial = String::new();
    let mut silent_ms: u64 = 0;
    let mut speech_since_pause = false;

    let mut inflight: Option<LocalTask> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(LOCAL_WS_TICK_MS));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_dispatch_at = tokio::time::Instant::now();

    loop {
        tokio::select! {
            result = async {
                (&mut inflight.as_mut().expect("guarded by if").2).await
            }, if inflight.is_some() => {
                let (snap_len, is_commit, _) = inflight.take().expect("guarded by if");
                match result {
                    Ok(Ok(text)) => {
                        if is_commit {
                            current_partial.clear();
                            if !text.is_empty() {
                                committed_text = join_transcript_segments(&committed_text, &text);
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "final", "text": committed_text})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    return false;
                                }
                            }
                        } else {
                            last_partial_len = snap_len;
                            if !text.is_empty() {
                                segment_emitted_partial = true;
                                current_partial = text;
                                let combined =
                                    join_transcript_segments(&committed_text, &current_partial);
                                if client_ws
                                    .send(Message::Text(
                                        json!({"type": "partial", "text": combined})
                                            .to_string()
                                            .into(),
                                    ))
                                    .await
                                    .is_err()
                                {
                                    return false;
                                }
                            }
                        }
                    }
                    Ok(Err(err)) => {
                        eprintln!("[multicc/ws-voice] Local ASR error: {err}");
                        if committed_text.is_empty() && current_partial.is_empty() {
                            return send_ws_error(client_ws, "local_asr_error", &err).await;
                        }
                    }
                    Err(_) => {}
                }
                try_dispatch_local_task(
                    app,
                    lang,
                    &mut inflight,
                    &mut segment_has_speech,
                    &mut segment_buf,
                    &mut preroll_buf,
                    &mut speech_since_pause,
                    &mut silent_ms,
                    &mut last_partial_len,
                    &mut segment_emitted_partial,
                    &mut current_partial,
                    &mut last_dispatch_at,
                );
            }
            _ = tick.tick() => {
                try_dispatch_local_task(
                    app,
                    lang,
                    &mut inflight,
                    &mut segment_has_speech,
                    &mut segment_buf,
                    &mut preroll_buf,
                    &mut speech_since_pause,
                    &mut silent_ms,
                    &mut last_partial_len,
                    &mut segment_emitted_partial,
                    &mut current_partial,
                    &mut last_dispatch_at,
                );
            }
            frame = client_ws.next() => {
                match frame {
                    Some(Ok(Message::Binary(raw))) => {
                        let aligned = align_pcm16(&mut pending_byte, &raw);
                        if !aligned.is_empty() {
                            let chunk_ms = (aligned.len() as u64) * 1000
                                / ((LOCAL_WS_SAMPLE_RATE as u64) * 2);
                            if pcm16_has_speech(&aligned) {
                                if !segment_has_speech {
                                    segment_buf.extend_from_slice(&preroll_buf);
                                    preroll_buf.clear();
                                }
                                segment_has_speech = true;
                                speech_since_pause = true;
                                silent_ms = 0;
                            } else if segment_has_speech {
                                silent_ms = silent_ms.saturating_add(chunk_ms.max(20));
                            } else {
                                preroll_buf.extend_from_slice(&aligned);
                                if preroll_buf.len() > LOCAL_WS_PREROLL_BYTES {
                                    let excess = (preroll_buf.len() - LOCAL_WS_PREROLL_BYTES) & !1;
                                    preroll_buf.drain(..excess);
                                }
                            }
                            if segment_has_speech
                                && segment_buf.len().saturating_add(aligned.len())
                                    <= LOCAL_WS_MAX_SEGMENT_BYTES + 64_000
                            {
                                segment_buf.extend_from_slice(&aligned);
                            }
                            try_dispatch_local_task(
                                app,
                                lang,
                                &mut inflight,
                                &mut segment_has_speech,
                                &mut segment_buf,
                                &mut preroll_buf,
                                &mut speech_since_pause,
                                &mut silent_ms,
                                &mut last_partial_len,
                                &mut segment_emitted_partial,
                                &mut current_partial,
                                &mut last_dispatch_at,
                            );
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
                            match parsed.get("type").and_then(Value::as_str) {
                                Some("stop") => {
                                    // Await inflight commit so we don't lose an earlier pause segment.
                                    if let Some((snap_len, is_commit, handle)) = inflight.take() {
                                        if is_commit {
                                            current_partial.clear();
                                            if let Ok(Ok(t)) = handle.await {
                                                if !t.is_empty() {
                                                    committed_text =
                                                        join_transcript_segments(&committed_text, &t);
                                                }
                                            }
                                        } else if snap_len == segment_buf.len() {
                                            if let Ok(Ok(t)) = handle.await {
                                                last_partial_len = snap_len;
                                                if !t.is_empty() {
                                                    current_partial = t;
                                                }
                                            }
                                        } else {
                                            handle.abort();
                                        }
                                    }

                                    if segment_has_speech
                                        && segment_buf.len() > last_partial_len
                                        && segment_buf.len() >= 3200
                                    {
                                        match transcribe_pcm_local(app, segment_buf, lang).await {
                                            Ok(t) => {
                                                if !t.is_empty() {
                                                    committed_text =
                                                        join_transcript_segments(&committed_text, &t);
                                                    current_partial.clear();
                                                }
                                            }
                                            Err(err)
                                                if committed_text.is_empty()
                                                    && current_partial.is_empty() =>
                                            {
                                                return send_ws_error(
                                                    client_ws,
                                                    "local_asr_error",
                                                    &err,
                                                )
                                                .await;
                                            }
                                            Err(_) => {}
                                        }
                                    } else if !current_partial.is_empty() {
                                        committed_text = join_transcript_segments(
                                            &committed_text,
                                            &current_partial,
                                        );
                                        current_partial.clear();
                                    }

                                    if !committed_text.is_empty()
                                        && client_ws
                                            .send(Message::Text(
                                                json!({"type": "final", "text": committed_text})
                                                    .to_string()
                                                    .into(),
                                            ))
                                            .await
                                            .is_err()
                                    {
                                        return false;
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": committed_text})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("cancel") => {
                                    if let Some((_, _, handle)) = inflight.take() {
                                        handle.abort();
                                    }
                                    return client_ws
                                        .send(Message::Text(
                                            json!({"type": "done", "text": "", "cancelled": true})
                                                .to_string()
                                                .into(),
                                        ))
                                        .await
                                        .is_ok();
                                }
                                Some("ping") => {
                                    let send_res = client_ws
                                        .send(Message::Text(
                                            json!({"type": "pong"}).to_string().into(),
                                        ))
                                        .await;
                                    if send_res.is_err() {
                                        if let Some((_, _, handle)) = inflight.take() {
                                            handle.abort();
                                        }
                                        return false;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            if let Some((_, _, handle)) = inflight.take() {
                                handle.abort();
                            }
                            return false;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => {
                        if let Some((_, _, handle)) = inflight.take() {
                            handle.abort();
                        }
                        return false;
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
    fn auto_provider_selection_prefers_local_then_cloud() {
        assert_eq!(
            select_auto_provider(true, true, true, true, true),
            Some(AsrProvider::Local)
        );
        assert_eq!(
            select_auto_provider(false, true, true, true, true),
            Some(AsrProvider::OpenAi)
        );
        assert_eq!(
            select_auto_provider(false, false, true, true, true),
            Some(AsrProvider::Volcano)
        );
        assert_eq!(
            select_auto_provider(false, false, false, true, true),
            Some(AsrProvider::FunAsr)
        );
        assert_eq!(
            select_auto_provider(false, false, false, false, true),
            Some(AsrProvider::Whisper)
        );
        assert_eq!(
            select_auto_provider(false, false, false, false, false),
            None
        );
    }

    #[test]
    fn extract_multipart_audio_bytes_finds_file_part() {
        let ct = "multipart/form-data; boundary=----MultiPartTest";
        let body = concat!(
            "------MultiPartTest\r\n",
            "Content-Disposition: form-data; name=\"model\"\r\n\r\n",
            "whisper-1\r\n",
            "------MultiPartTest\r\n",
            "Content-Disposition: form-data; name=\"file\"; filename=\"clip.wav\"\r\n",
            "Content-Type: audio/wav\r\n\r\n",
            "RIFFDATA\r\n",
            "------MultiPartTest--\r\n"
        );
        assert_eq!(
            extract_multipart_audio_bytes(ct, body.as_bytes()).as_deref(),
            Some(b"RIFFDATA".as_slice())
        );
        assert_eq!(
            extract_multipart_audio_bytes("audio/wav", b"RAW").as_deref(),
            Some(b"RAW".as_slice())
        );
    }

    #[test]
    fn join_transcript_segments_handles_cjk_and_ascii() {
        assert_eq!(join_transcript_segments("你好", "世界"), "你好世界");
        assert_eq!(join_transcript_segments("hello", "world"), "hello world");
        assert_eq!(join_transcript_segments("", "测试"), "测试");
    }

    #[test]
    fn pcm16_wav_and_speech_detection_work() {
        let silence = vec![0u8; 3200];
        assert!(!pcm16_has_speech(&silence));
        let mut tone = Vec::with_capacity(3200);
        for _ in 0..1600 {
            tone.extend_from_slice(&1200i16.to_le_bytes());
        }
        assert!(pcm16_has_speech(&tone));
        let wav = pcm16_to_wav(16_000, &tone);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + tone.len());
    }

    #[test]
    fn align_pcm16_handles_odd_byte_boundaries() {
        let mut pending = None;
        assert_eq!(align_pcm16(&mut pending, &[1, 2, 3]), vec![1, 2]);
        assert_eq!(pending, Some(3));
        assert_eq!(align_pcm16(&mut pending, &[4, 5, 6]), vec![3, 4, 5, 6]);
        assert_eq!(pending, None);
    }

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

    #[test]
    fn filter_short_foreign_hallucination_only_strips_short_kana_hangul_for_zh() {
        // Bogus short kana/hangul under 350ms for zh clients -> stripped.
        assert_eq!(filter_short_foreign_hallucination("いよ。", 220, "zh"), "");
        assert_eq!(filter_short_foreign_hallucination("あ。", 300, "zh-CN"), "");
        assert_eq!(
            filter_short_foreign_hallucination("아.", 200, "zh_Hans"),
            ""
        );

        // Legitimate Chinese and English short utterances -> preserved.
        assert_eq!(filter_short_foreign_hallucination("好", 200, "zh"), "好");
        assert_eq!(filter_short_foreign_hallucination("ok", 200, "zh"), "ok");
        assert_eq!(
            filter_short_foreign_hallucination("是的。", 220, "zh"),
            "是的。"
        );

        // Non-zh clients (e.g. Japanese / Korean / auto) -> preserved.
        assert_eq!(
            filter_short_foreign_hallucination("いよ。", 220, "ja"),
            "いよ。"
        );
        assert_eq!(filter_short_foreign_hallucination("아.", 200, "ko"), "아.");
        assert_eq!(
            filter_short_foreign_hallucination("いよ。", 220, "auto"),
            "いよ。"
        );

        // Longer voiced duration (>= 350ms) or longer kana phrase (> 3 chars) -> preserved.
        assert_eq!(
            filter_short_foreign_hallucination("いよ。", 350, "zh"),
            "いよ。"
        );
        assert_eq!(
            filter_short_foreign_hallucination("こんにちは", 250, "zh"),
            "こんにちは"
        );
    }

    #[test]
    fn should_dispatch_local_partial_fast_first_then_throttled() {
        // Below minimum audio threshold -> never dispatches.
        assert!(!should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES - 2,
            0,
            false,
            Duration::from_secs(5),
        ));

        // First partial in a segment bypasses the 700ms interval throttle.
        assert!(should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES,
            0,
            false,
            Duration::from_millis(0),
        ));

        // Subsequent partials require both new bytes AND >= 700ms elapsed.
        assert!(!should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES * 2,
            LOCAL_WS_MIN_NEW_BYTES,
            true,
            Duration::from_millis(200),
        ));
        assert!(should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES * 2,
            LOCAL_WS_MIN_NEW_BYTES,
            true,
            Duration::from_millis(LOCAL_WS_PARTIAL_INTERVAL_MS),
        ));

        // Insufficient new bytes since last partial -> skipped even after 700ms.
        assert!(!should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES + 3200,
            LOCAL_WS_MIN_NEW_BYTES,
            true,
            Duration::from_secs(2),
        ));

        // After commit resets segment_emitted_partial=false and last_partial_len=0,
        // the next segment triggers its first partial immediately again.
        assert!(should_dispatch_local_partial(
            LOCAL_WS_MIN_NEW_BYTES,
            0,
            false,
            Duration::from_millis(10),
        ));
    }

    #[test]
    fn early_audio_buffer_aligns_and_caps_retaining_latest_bytes() {
        assert_eq!(early_pcm_limit_bytes(16_000), 160_000);
        assert_eq!(early_pcm_limit_bytes(24_000), 240_000);
        assert_eq!(early_pcm_chunk_bytes(16_000), 6_400);
        assert_eq!(early_pcm_chunk_bytes(24_000), 9_600);

        let mut buf = EarlyAudioBuffer {
            buf: Vec::new(),
            pending_byte: None,
            max_bytes: 10,
        };
        buf.push(&[1, 2, 3]);
        assert_eq!(buf.buf, vec![1, 2]);
        assert_eq!(buf.pending_byte, Some(3));

        buf.push(&[4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(buf.buf.len(), 10);
        assert_eq!(buf.buf.len() & 1, 0);
        assert_eq!(buf.buf, vec![3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(buf.pending_byte, None);

        // Overflowing again keeps the latest 10 bytes on an even boundary.
        buf.push(&[13, 14, 15, 16, 17]);
        assert_eq!(buf.buf, vec![7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        assert_eq!(buf.pending_byte, Some(17));
    }

    async fn make_duplex_ws_pair() -> (
        WebSocketStream<tokio::io::DuplexStream>,
        WebSocketStream<tokio::io::DuplexStream>,
    ) {
        let (a, b) = tokio::io::duplex(256 * 1024);
        let server_ws = WebSocketStream::from_raw_socket(a, Role::Server, None).await;
        let client_ws = WebSocketStream::from_raw_socket(b, Role::Client, None).await;
        (server_ws, client_ws)
    }

    async fn recv_json<S>(ws: &mut WebSocketStream<S>) -> Value
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        let msg = tokio::time::timeout(Duration::from_secs(3), ws.next())
            .await
            .expect("ws recv timeout")
            .expect("ws stream open")
            .expect("ws frame ok");
        match msg {
            Message::Text(text) => serde_json::from_str(&text).expect("valid json"),
            other => panic!("expected text json frame, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn volcano_parallel_dial_sends_ready_immediately_and_flushes_early_pcm_and_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/sauc");

        let upstream_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            // Simulate slow cloud TLS/WS handshake (120ms).
            tokio::time::sleep(Duration::from_millis(120)).await;
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();

            let mut received_frames: Vec<(u8, i32, Vec<u8>)> = Vec::new();
            while let Some(Ok(Message::Binary(raw))) = ws.next().await {
                let (kind, seq, payload) =
                    multicc_core::voice_asr::response(&raw).expect("valid volcano frame");
                received_frames.push((kind, seq, payload));
                if seq < 0 {
                    let resp = multicc_core::voice_asr::frame(
                        0x9,
                        0x3,
                        true,
                        Some(seq),
                        r#"{"result":{"text":"你好火山","definite":true}}"#.as_bytes(),
                    )
                    .unwrap();
                    ws.send(Message::Binary(resp.into())).await.unwrap();
                    break;
                }
            }
            received_frames
        });

        let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
        let turn_task = tokio::spawn(async move {
            run_volcano_turn_with_config(
                &mut server_ws,
                &ws_url,
                "test-app",
                "test-token",
                DEFAULT_VOLC_RESOURCE_ID,
                "mc_test",
                "zh",
            )
            .await
        });

        let t0 = tokio::time::Instant::now();
        let ready = recv_json(&mut client_ws).await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["provider"], "volcano");
        assert_eq!(ready["sampleRate"], 16000);
        // `ready` must arrive immediately, well before the 120ms upstream delay.
        assert!(t0.elapsed() < Duration::from_millis(90));

        // Stream 10,000 bytes (odd split) + stop while upstream is still handshaking.
        let pcm: Vec<u8> = (0..10_000usize).map(|i| (i & 0xff) as u8).collect();
        client_ws
            .send(Message::Binary(pcm[..3333].to_vec().into()))
            .await
            .unwrap();
        client_ws
            .send(Message::Binary(pcm[3333..].to_vec().into()))
            .await
            .unwrap();
        client_ws
            .send(Message::Text(json!({"type": "stop"}).to_string().into()))
            .await
            .unwrap();

        let final_msg = recv_json(&mut client_ws).await;
        assert_eq!(final_msg["type"], "final");
        assert_eq!(final_msg["text"], "你好火山");
        let done_msg = recv_json(&mut client_ws).await;
        assert_eq!(done_msg["type"], "done");
        assert_eq!(done_msg["text"], "你好火山");

        assert!(turn_task.await.unwrap());
        let frames = upstream_task.await.unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!((frames[0].0, frames[0].1), (0x1, 1));
        assert_eq!(
            (frames[1].0, frames[1].1, frames[1].2.len()),
            (0x2, 2, 6400)
        );
        assert_eq!(
            (frames[2].0, frames[2].1, frames[2].2.len()),
            (0x2, 3, 3600)
        );
        assert_eq!((frames[3].0, frames[3].1, frames[3].2.len()), (0x2, -4, 0));
        let mut combined = Vec::new();
        combined.extend_from_slice(&frames[1].2);
        combined.extend_from_slice(&frames[2].2);
        assert_eq!(combined, pcm);
    }

    #[tokio::test]
    async fn openai_parallel_dial_flushes_9600b_chunks_and_commit_on_early_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/v1/realtime?intent=transcription");

        let upstream_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut events: Vec<Value> = Vec::new();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let v: Value = serde_json::from_str(&text).unwrap();
                let is_commit =
                    v.get("type").and_then(Value::as_str) == Some("input_audio_buffer.commit");
                events.push(v);
                if is_commit {
                    ws.send(Message::Text(
                        json!({
                            "type": "conversation.item.input_audio_transcription.completed",
                            "transcript": "hello openai"
                        })
                        .to_string()
                        .into(),
                    ))
                    .await
                    .unwrap();
                    break;
                }
            }
            events
        });

        let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
        let turn_task = tokio::spawn(async move {
            run_openai_turn_with_config(
                &mut server_ws,
                &ws_url,
                "sk-test",
                DEFAULT_OPENAI_REALTIME_MODEL,
                24_000,
                "en",
            )
            .await
        });

        let ready = recv_json(&mut client_ws).await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["provider"], "openai");
        assert_eq!(ready["sampleRate"], 24000);

        let pcm: Vec<u8> = (0..12_000usize).map(|i| ((i * 7) & 0xff) as u8).collect();
        client_ws
            .send(Message::Binary(pcm.clone().into()))
            .await
            .unwrap();
        client_ws
            .send(Message::Text(json!({"type": "stop"}).to_string().into()))
            .await
            .unwrap();

        let final_msg = recv_json(&mut client_ws).await;
        assert_eq!(final_msg["type"], "final");
        assert_eq!(final_msg["text"], "hello openai");
        let done_msg = recv_json(&mut client_ws).await;
        assert_eq!(done_msg["type"], "done");
        assert_eq!(done_msg["text"], "hello openai");

        assert!(turn_task.await.unwrap());
        let events = upstream_task.await.unwrap();
        assert_eq!(events.len(), 4);
        assert_eq!(events[0]["type"], "transcription_session.update");
        assert_eq!(events[1]["type"], "input_audio_buffer.append");
        assert_eq!(events[2]["type"], "input_audio_buffer.append");
        assert_eq!(events[3]["type"], "input_audio_buffer.commit");
        let c1 = STANDARD
            .decode(events[1]["audio"].as_str().unwrap())
            .unwrap();
        let c2 = STANDARD
            .decode(events[2]["audio"].as_str().unwrap())
            .unwrap();
        assert_eq!(c1.len(), 9600);
        assert_eq!(c2.len(), 2400);
        let mut combined = c1;
        combined.extend_from_slice(&c2);
        assert_eq!(combined, pcm);
    }

    #[tokio::test]
    async fn funasr_parallel_dial_flushes_6400b_chunks_and_finish_on_early_stop() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/funasr");

        let upstream_task = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_millis(100)).await;
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut init_seen = false;
            let mut chunks: Vec<Vec<u8>> = Vec::new();
            let mut finish_seen = false;
            while let Some(Ok(msg)) = ws.next().await {
                match msg {
                    Message::Text(text) => {
                        let v: Value = serde_json::from_str(&text).unwrap();
                        if v.get("is_speaking").and_then(Value::as_bool) == Some(true) {
                            init_seen = true;
                        } else if v.get("is_speaking").and_then(Value::as_bool) == Some(false) {
                            finish_seen = true;
                            ws.send(Message::Text(
                                json!({"text": "你好FunASR", "is_final": true})
                                    .to_string()
                                    .into(),
                            ))
                            .await
                            .unwrap();
                            break;
                        }
                    }
                    Message::Binary(b) => chunks.push(b.to_vec()),
                    _ => {}
                }
            }
            (init_seen, chunks, finish_seen)
        });

        let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
        let turn_task = tokio::spawn(async move {
            run_funasr_turn_with_config(&mut server_ws, &ws_url, "2pass", "zh").await
        });

        let ready = recv_json(&mut client_ws).await;
        assert_eq!(ready["type"], "ready");
        assert_eq!(ready["provider"], "funasr");
        assert_eq!(ready["sampleRate"], 16000);

        let pcm: Vec<u8> = (0..8_000usize).map(|i| ((i * 13) & 0xff) as u8).collect();
        client_ws
            .send(Message::Binary(pcm.clone().into()))
            .await
            .unwrap();
        client_ws
            .send(Message::Text(json!({"type": "stop"}).to_string().into()))
            .await
            .unwrap();

        let done_msg = recv_json(&mut client_ws).await;
        assert_eq!(done_msg["type"], "done");
        assert_eq!(done_msg["text"], "你好FunASR");

        assert!(turn_task.await.unwrap());
        let (init_seen, chunks, finish_seen) = upstream_task.await.unwrap();
        assert!(init_seen);
        assert!(finish_seen);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 6400);
        assert_eq!(chunks[1].len(), 1600);
        let mut combined = chunks[0].clone();
        combined.extend_from_slice(&chunks[1]);
        assert_eq!(combined, pcm);
    }

    #[tokio::test]
    async fn parallel_dial_cancel_aborts_immediately_and_keeps_client_alive() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let ws_url = format!("ws://{addr}/hang");

        // Accept TCP but never complete WebSocket upgrade.
        let _hang_server = tokio::spawn(async move {
            if let Ok((_tcp, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
        });

        let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
        let turn_task = tokio::spawn(async move {
            run_funasr_turn_with_config(&mut server_ws, &ws_url, "2pass", "zh").await
        });

        let ready = recv_json(&mut client_ws).await;
        assert_eq!(ready["type"], "ready");

        client_ws
            .send(Message::Text(json!({"type": "cancel"}).to_string().into()))
            .await
            .unwrap();

        let done = recv_json(&mut client_ws).await;
        assert_eq!(done["type"], "done");
        assert_eq!(done["cancelled"], true);
        assert!(turn_task.await.unwrap());
    }

    #[tokio::test]
    async fn parallel_dial_invalid_url_fails_before_ready_and_unreachable_sends_error() {
        // 1. Invalid scheme fails local validation before `ready`.
        let (mut server_ws, mut client_ws) = make_duplex_ws_pair().await;
        let t1 = tokio::spawn(async move {
            run_funasr_turn_with_config(&mut server_ws, "http://127.0.0.1:10095", "2pass", "zh")
                .await
        });
        let err1 = recv_json(&mut client_ws).await;
        assert_eq!(err1["type"], "error");
        assert_eq!(err1["code"], "asr_invalid_url");
        assert!(t1.await.unwrap());

        // 2. Valid URL to a closed port sends `ready` first, then upstream error.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_addr = listener.local_addr().unwrap();
        drop(listener);
        let closed_url = format!("ws://{closed_addr}/closed");

        let (mut server_ws2, mut client_ws2) = make_duplex_ws_pair().await;
        let t2 = tokio::spawn(async move {
            run_funasr_turn_with_config(&mut server_ws2, &closed_url, "2pass", "zh").await
        });
        let ready = recv_json(&mut client_ws2).await;
        assert_eq!(ready["type"], "ready");
        let err2 = recv_json(&mut client_ws2).await;
        assert_eq!(err2["type"], "error");
        assert_eq!(err2["code"], "asr_upstream_unreachable");
        assert!(t2.await.unwrap());
    }
}
