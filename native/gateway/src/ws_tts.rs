//! 无 Node 模式下的语音合成（TTS）WebSocket 服务：`WS /ws/tts`。
//!
//! 对齐前端 `VoiceOutput`（`public/voice-output.js`）、`VoiceCallService`（Flutter）
//! 以及历史 `tts-service.cjs` 协议：
//! - `ping` → `pong`
//! - `start` / `speak` / `synthesize` → 按 `provider`（`edge` / `openai` / `volcano`）流式合成，
//!   依次发送 `ready`、`audio_start`、二进制音频帧（MP3 / PCM）、`audio_end`、`done`
//! - `stop` / `cancel` → 立即中止当前合成（kill 子进程 / 取消上游请求）

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use base64::{engine::general_purpose::STANDARD, Engine};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use multicc_core::auth_runtime::Request as AuthRequest;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use crate::ws_chat;
use crate::ws_machines::Io;

const TTS_SAMPLE_RATE: u32 = 24000;
const EDGE_TIMEOUT: Duration = Duration::from_secs(60);
const HTTP_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HTTP_HEADERS_TIMEOUT: Duration = Duration::from_secs(60);
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const AUDIO_CHUNK_SIZE: usize = 16 * 1024;
const DEFAULT_EDGE_VOICE: &str = "zh-CN-XiaoxiaoNeural";
const DEFAULT_OPENAI_TTS_URL: &str = "https://api.openai.com/v1/audio/speech";
const DEFAULT_OPENAI_TTS_MODEL: &str = "tts-1";
const DEFAULT_OPENAI_TTS_VOICE: &str = "alloy";
const DEFAULT_VOLC_TTS_URL: &str = "https://openspeech.bytedance.com/api/v1/tts";
const DEFAULT_VOLC_TTS_VOICE: &str = "zh_female_cancan_mars_bigtts";
const DEFAULT_VOLC_TTS_CLUSTER: &str = "volcano_tts";

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn claims_ws(path: &str) -> bool {
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    trimmed.eq_ignore_ascii_case("/ws/tts")
}

fn config_non_empty(app: &App, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = app.voice_native.settings.effective_env(key) {
            return Some(value);
        }
    }
    None
}

fn query_ticket(request: &Request<Body>) -> Option<String> {
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "ticket")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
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

pub async fn handle_ws(
    app: Arc<App>,
    peer: SocketAddr,
    mut request: Request<Body>,
) -> Response<Body> {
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
        serve_tts_session(Arc::clone(&app), ws).await;
    });

    builder
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .body(Body::empty())
        .expect("tts websocket upgrade")
}

#[derive(Debug)]
struct SynthRequest {
    provider: String,
    text: String,
    voice: Option<String>,
    rate: Option<String>,
    seq: Option<Value>,
}

enum SynthOut {
    Text(String),
    Binary(Vec<u8>),
    Finished,
}

struct ActiveSynth {
    abort: AbortHandle,
    rx: mpsc::Receiver<SynthOut>,
}

impl ActiveSynth {
    fn cancel(self) {
        self.abort.abort();
    }
}

async fn recv_active(active: &mut Option<ActiveSynth>) -> Option<SynthOut> {
    match active.as_mut() {
        Some(task) => task.rx.recv().await,
        None => std::future::pending().await,
    }
}

fn with_seq(mut payload: Value, seq: Option<&Value>) -> String {
    if let (Some(seq), Some(obj)) = (seq, payload.as_object_mut()) {
        if !seq.is_null() {
            obj.insert("seq".to_owned(), seq.clone());
        }
    }
    payload.to_string()
}

fn error_json(code: &str, message: &str, seq: Option<&Value>) -> String {
    with_seq(
        json!({
            "type": "error",
            "code": code,
            "message": message,
            "error": message,
        }),
        seq,
    )
}

async fn serve_tts_session<S>(app: Arc<App>, mut client_ws: WebSocketStream<S>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut active: Option<ActiveSynth> = None;

    loop {
        tokio::select! {
            out = recv_active(&mut active) => {
                match out {
                    Some(SynthOut::Text(text)) => {
                        if client_ws.send(Message::Text(text.into())).await.is_err() {
                            if let Some(task) = active.take() {
                                task.cancel();
                            }
                            return;
                        }
                    }
                    Some(SynthOut::Binary(bytes)) => {
                        if client_ws.send(Message::Binary(bytes.into())).await.is_err() {
                            if let Some(task) = active.take() {
                                task.cancel();
                            }
                            return;
                        }
                    }
                    Some(SynthOut::Finished) | None => {
                        active = None;
                    }
                }
            }
            frame = client_ws.next() => {
                let msg = match frame {
                    Some(Ok(msg)) => msg,
                    Some(Err(_)) | None => {
                        if let Some(task) = active.take() {
                            task.cancel();
                        }
                        return;
                    }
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
                                    if let Some(task) = active.take() {
                                        task.cancel();
                                    }
                                    return;
                                }
                            }
                            Some("stop" | "cancel") => {
                                if let Some(task) = active.take() {
                                    task.cancel();
                                }
                            }
                            Some("start" | "speak" | "synthesize") => {
                                if let Some(task) = active.take() {
                                    task.cancel();
                                }
                                let seq = parsed.get("seq").cloned();
                                let text = parsed
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .unwrap_or("")
                                    .to_owned();
                                if text.is_empty() {
                                    let err = error_json("tts_empty_text", "Text is empty", seq.as_ref());
                                    if client_ws.send(Message::Text(err.into())).await.is_err() {
                                        return;
                                    }
                                    continue;
                                }
                                let provider = parsed
                                    .get("provider")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_ascii_lowercase)
                                    .or_else(|| {
                                        config_non_empty(&app, &["TTS_PROVIDER"])
                                            .map(|s| s.to_ascii_lowercase())
                                    })
                                    .unwrap_or_else(|| "edge".to_owned());
                                let voice = parsed
                                    .get("voice")
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_owned);
                                let rate = parsed
                                    .get("rate")
                                    .and_then(|v| match v {
                                        Value::String(s) => {
                                            let t = s.trim();
                                            (!t.is_empty()).then(|| t.to_owned())
                                        }
                                        Value::Number(n) => Some(n.to_string()),
                                        _ => None,
                                    });
                                let req = SynthRequest {
                                    provider,
                                    text,
                                    voice,
                                    rate,
                                    seq,
                                };
                                let (tx, rx) = mpsc::channel(32);
                                let synth_app = Arc::clone(&app);
                                let handle = tokio::spawn(async move {
                                    run_synthesis(synth_app, req, tx).await;
                                });
                                active = Some(ActiveSynth {
                                    abort: handle.abort_handle(),
                                    rx,
                                });
                            }
                            _ => {}
                        }
                    }
                    Message::Ping(payload) => {
                        if client_ws.send(Message::Pong(payload)).await.is_err() {
                            if let Some(task) = active.take() {
                                task.cancel();
                            }
                            return;
                        }
                    }
                    Message::Close(_) => {
                        if let Some(task) = active.take() {
                            task.cancel();
                        }
                        let _ = client_ws.close(None).await;
                        return;
                    }
                    _ => {}
                }
            }
        }
    }
}

async fn emit_start_frames(
    tx: &mpsc::Sender<SynthOut>,
    provider: &str,
    format: &str,
    sample_rate: u32,
    seq: Option<&Value>,
) -> bool {
    let ready = with_seq(
        json!({
            "type": "ready",
            "provider": provider,
            "sampleRate": sample_rate,
            "format": format,
        }),
        seq,
    );
    if tx.send(SynthOut::Text(ready)).await.is_err() {
        return false;
    }
    let audio_start = with_seq(
        json!({
            "type": "audio_start",
            "provider": provider,
            "sampleRate": sample_rate,
            "format": format,
        }),
        seq,
    );
    tx.send(SynthOut::Text(audio_start)).await.is_ok()
}

async fn emit_end_frames(tx: &mpsc::Sender<SynthOut>, provider: &str, seq: Option<&Value>) {
    let audio_end = with_seq(
        json!({
            "type": "audio_end",
            "provider": provider,
        }),
        seq,
    );
    let _ = tx.send(SynthOut::Text(audio_end)).await;
    let done = with_seq(
        json!({
            "type": "done",
            "provider": provider,
        }),
        seq,
    );
    let _ = tx.send(SynthOut::Text(done)).await;
}

async fn run_synthesis(app: Arc<App>, req: SynthRequest, tx: mpsc::Sender<SynthOut>) {
    match req.provider.as_str() {
        "openai" => synthesize_openai(&app, &req, &tx).await,
        "volcano" => synthesize_volcano(&app, &req, &tx).await,
        _ => synthesize_edge(&app, &req, &tx).await,
    }
    let _ = tx.send(SynthOut::Finished).await;
}

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn find_executable_on_path(name: &str) -> Option<PathBuf> {
    let candidate = Path::new(name);
    if candidate.components().count() > 1 {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let full = dir.join(name);
        if full.is_file() {
            return Some(full);
        }
        #[cfg(windows)]
        {
            let with_exe = dir.join(format!("{name}.exe"));
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

fn tts_http_client(loopback: bool) -> Result<reqwest::Client, reqwest::Error> {
    static LOOPBACK_CLIENT: std::sync::OnceLock<Option<reqwest::Client>> =
        std::sync::OnceLock::new();
    static SYSTEM_CLIENT: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();
    let slot = if loopback {
        &LOOPBACK_CLIENT
    } else {
        &SYSTEM_CLIENT
    };
    if let Some(c) = slot.get().and_then(|o| o.clone()) {
        return Ok(c);
    }
    let mut builder = reqwest::Client::builder().connect_timeout(HTTP_CONNECT_TIMEOUT);
    if loopback {
        builder = builder.no_proxy();
    }
    let built = builder.build()?;
    let _ = slot.set(Some(built.clone()));
    Ok(built)
}

struct EdgeCmdCacheEntry {
    override_cmd: Option<String>,
    home_dir: PathBuf,
    command: (String, Vec<String>),
}

fn resolve_edge_tts_command(app: &App) -> Option<(String, Vec<String>)> {
    static CACHED_EDGE_CMD: std::sync::LazyLock<std::sync::Mutex<Option<EdgeCmdCacheEntry>>> =
        std::sync::LazyLock::new(|| std::sync::Mutex::new(None));

    let override_cmd = config_non_empty(app, &["EDGE_TTS_CMD"]);
    if let Some(entry) = CACHED_EDGE_CMD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        if entry.override_cmd == override_cmd
            && entry.home_dir == app.home_dir
            && Path::new(&entry.command.0).is_file()
        {
            return Some(entry.command.clone());
        }
    }

    let found_cmd = resolve_edge_tts_command_uncached(app, override_cmd.as_deref());
    if let Some(ref cmd) = found_cmd {
        *CACHED_EDGE_CMD.lock().unwrap_or_else(|e| e.into_inner()) = Some(EdgeCmdCacheEntry {
            override_cmd,
            home_dir: app.home_dir.clone(),
            command: cmd.clone(),
        });
    }
    found_cmd
}

fn resolve_edge_tts_command_uncached(
    app: &App,
    override_cmd: Option<&str>,
) -> Option<(String, Vec<String>)> {
    if let Some(override_cmd) = override_cmd {
        if let Some(found) = find_executable_on_path(override_cmd) {
            return Some((found.to_string_lossy().into_owned(), Vec::new()));
        }
    }

    if let Some(found) = find_executable_on_path("edge-tts") {
        return Some((found.to_string_lossy().into_owned(), Vec::new()));
    }

    let mut fallback_dirs: Vec<PathBuf> = vec![
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    if !app.home_dir.as_os_str().is_empty() {
        fallback_dirs.push(app.home_dir.join(".local/bin"));
        if let Ok(entries) = std::fs::read_dir(app.home_dir.join("Library/Python")) {
            for entry in entries.flatten() {
                fallback_dirs.push(entry.path().join("bin"));
            }
        }
    }
    for dir in fallback_dirs {
        let bin = dir.join(if cfg!(windows) {
            "edge-tts.exe"
        } else {
            "edge-tts"
        });
        if bin.is_file() {
            return Some((bin.to_string_lossy().into_owned(), Vec::new()));
        }
    }

    let python_candidates: &[&str] = if cfg!(windows) {
        &["python", "python3"]
    } else {
        &["python3", "python"]
    };
    for py in python_candidates {
        let Some(py_path) = find_executable_on_path(py) else {
            continue;
        };
        let ok = std::process::Command::new(&py_path)
            .args(["-c", "import edge_tts"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if ok {
            return Some((
                py_path.to_string_lossy().into_owned(),
                vec!["-m".to_owned(), "edge_tts".to_owned()],
            ));
        }
    }
    None
}

fn sanitize_edge_rate(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return "+0%".to_owned();
    };
    if raw.len() <= 12
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'%'))
        && raw.ends_with('%')
    {
        raw.to_owned()
    } else {
        "+0%".to_owned()
    }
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

async fn synthesize_edge(app: &Arc<App>, req: &SynthRequest, tx: &mpsc::Sender<SynthOut>) {
    let probe_app = Arc::clone(app);
    let resolved = tokio::task::spawn_blocking(move || resolve_edge_tts_command(&probe_app))
        .await
        .ok()
        .flatten();
    let Some((program, prefix_args)) = resolved else {
        let msg =
            "edge-tts 未安装或不可用（请执行 pip install edge-tts 或在设置里切换 TTS 提供方）";
        let _ = tx
            .send(SynthOut::Text(error_json(
                "edge_tts_unavailable",
                msg,
                req.seq.as_ref(),
            )))
            .await;
        return;
    };

    let voice = req
        .voice
        .clone()
        .or_else(|| config_non_empty(app, &["EDGE_TTS_VOICE"]))
        .unwrap_or_else(|| DEFAULT_EDGE_VOICE.to_owned());
    let rate = sanitize_edge_rate(req.rate.as_deref());

    let seq_num = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp_path = std::env::temp_dir().join(format!(
        "multicc-edge-tts-{}-{seq_num}.mp3",
        std::process::id()
    ));
    let _temp_guard = TempFileGuard(temp_path.clone());

    let mut cmd = Command::new(&program);
    cmd.args(&prefix_args)
        .arg("--voice")
        .arg(&voice)
        .arg("--text")
        .arg(&req.text)
        .arg(format!("--rate={rate}"))
        .arg("--volume=+0%")
        .arg("--write-media")
        .arg(&temp_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(proxy) = env_proxy_for_url("https://speech.platform.bing.com") {
        cmd.arg("--proxy").arg(proxy);
    }

    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            let msg = format!("edge-tts 启动失败：{error}（请安装 edge-tts 或切换 TTS 提供方）");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "edge_tts_spawn_failed",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let output = match tokio::time::timeout(EDGE_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(output)) => output,
        Ok(Err(error)) => {
            let msg = format!("edge-tts 执行失败：{error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "edge_tts_exec_failed",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
        Err(_) => {
            let msg = "edge-tts 合成超时";
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "edge_tts_timeout",
                    msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim().chars().take(240).collect::<String>();
        let msg = if detail.is_empty() {
            format!("edge-tts exited with status {}", output.status)
        } else {
            format!("edge-tts failed: {detail}")
        };
        let _ = tx
            .send(SynthOut::Text(error_json(
                "edge_tts_failed",
                &msg,
                req.seq.as_ref(),
            )))
            .await;
        return;
    }

    let mut file = match tokio::fs::File::open(&temp_path).await {
        Ok(f) => f,
        Err(error) => {
            let msg = format!("edge-tts 未生成音频输出：{error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "edge_tts_empty",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    if !emit_start_frames(tx, "edge", "mp3", TTS_SAMPLE_RATE, req.seq.as_ref()).await {
        return;
    }

    let mut buf = vec![0u8; AUDIO_CHUNK_SIZE];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => {
                if tx.send(SynthOut::Binary(buf[..n].to_vec())).await.is_err() {
                    return;
                }
            }
            Err(error) => {
                let msg = format!("读取 edge-tts 音频失败：{error}");
                let _ = tx
                    .send(SynthOut::Text(error_json(
                        "edge_tts_read_failed",
                        &msg,
                        req.seq.as_ref(),
                    )))
                    .await;
                return;
            }
        }
    }

    emit_end_frames(tx, "edge", req.seq.as_ref()).await;
}

fn normalize_openai_tts_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_OPENAI_TTS_URL.to_owned();
    }
    if trimmed.ends_with("/audio/speech") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/audio/speech")
    }
}

async fn synthesize_openai(app: &Arc<App>, req: &SynthRequest, tx: &mpsc::Sender<SynthOut>) {
    let Some(api_key) = config_non_empty(app, &["OPENAI_TTS_API_KEY", "OPENAI_API_KEY"]) else {
        let _ = tx
            .send(SynthOut::Text(error_json(
                "openai_tts_not_configured",
                "OPENAI_TTS_API_KEY 未配置",
                req.seq.as_ref(),
            )))
            .await;
        return;
    };

    let url = config_non_empty(app, &["OPENAI_TTS_URL"])
        .map(|u| normalize_openai_tts_url(&u))
        .unwrap_or_else(|| DEFAULT_OPENAI_TTS_URL.to_owned());
    let model = config_non_empty(app, &["OPENAI_TTS_MODEL"])
        .unwrap_or_else(|| DEFAULT_OPENAI_TTS_MODEL.to_owned());
    let voice = req
        .voice
        .clone()
        .or_else(|| config_non_empty(app, &["OPENAI_TTS_VOICE"]))
        .unwrap_or_else(|| DEFAULT_OPENAI_TTS_VOICE.to_owned());

    let mut payload = json!({
        "model": model,
        "input": req.text,
        "voice": voice,
        "response_format": "mp3",
    });
    if let Some(speed) = req
        .rate
        .as_deref()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|v| v.is_finite() && (0.25..=4.0).contains(v))
    {
        payload["speed"] = json!(speed);
    }

    let client = match tts_http_client(is_loopback_url(&url)) {
        Ok(c) => c,
        Err(error) => {
            let msg = format!("OpenAI TTS client error: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "openai_tts_client_error",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let resp = match tokio::time::timeout(
        HTTP_HEADERS_TIMEOUT,
        client
            .post(&url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .json(&payload)
            .send(),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(error)) => {
            let msg = format!("OpenAI TTS request failed: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "openai_tts_unreachable",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
        Err(_) => {
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "openai_tts_timeout",
                    "OpenAI TTS request timed out",
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    if !resp.status().is_success() {
        let status = resp.status().as_u16();
        let body = resp.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(200).collect();
        let msg = format!("OpenAI TTS failed: {status} - {snippet}");
        let _ = tx
            .send(SynthOut::Text(error_json(
                "openai_tts_failed",
                &msg,
                req.seq.as_ref(),
            )))
            .await;
        return;
    }

    if !emit_start_frames(tx, "openai", "mp3", TTS_SAMPLE_RATE, req.seq.as_ref()).await {
        return;
    }

    let mut stream = resp.bytes_stream();
    while let Some(item) = stream.next().await {
        match item {
            Ok(bytes) if !bytes.is_empty() => {
                if tx.send(SynthOut::Binary(bytes.to_vec())).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(error) => {
                let msg = format!("OpenAI TTS stream error: {error}");
                let _ = tx
                    .send(SynthOut::Text(error_json(
                        "openai_tts_stream_error",
                        &msg,
                        req.seq.as_ref(),
                    )))
                    .await;
                return;
            }
        }
    }

    emit_end_frames(tx, "openai", req.seq.as_ref()).await;
}

struct VolcanoTtsCfg {
    url: String,
    app_id: String,
    access_token: String,
    voice: String,
    cluster: String,
}

async fn synthesize_volcano(app: &Arc<App>, req: &SynthRequest, tx: &mpsc::Sender<SynthOut>) {
    let Some(app_id) = config_non_empty(app, &["VOLC_TTS_APP_ID"]) else {
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_not_configured",
                "VOLC_TTS_APP_ID 未配置",
                req.seq.as_ref(),
            )))
            .await;
        return;
    };
    let Some(access_token) = config_non_empty(app, &["VOLC_TTS_ACCESS_TOKEN"]) else {
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_not_configured",
                "VOLC_TTS_ACCESS_TOKEN 未配置",
                req.seq.as_ref(),
            )))
            .await;
        return;
    };

    let cfg = VolcanoTtsCfg {
        url: config_non_empty(app, &["VOLC_TTS_URL"])
            .unwrap_or_else(|| DEFAULT_VOLC_TTS_URL.to_owned()),
        app_id,
        access_token,
        voice: req
            .voice
            .clone()
            .or_else(|| config_non_empty(app, &["VOLC_TTS_VOICE"]))
            .unwrap_or_else(|| DEFAULT_VOLC_TTS_VOICE.to_owned()),
        cluster: config_non_empty(app, &["VOLC_TTS_CLUSTER"])
            .unwrap_or_else(|| DEFAULT_VOLC_TTS_CLUSTER.to_owned()),
    };

    let lower = cfg.url.to_ascii_lowercase();
    if lower.starts_with("ws://") || lower.starts_with("wss://") {
        synthesize_volcano_ws(&cfg, req, tx).await;
    } else {
        synthesize_volcano_http(&cfg, req, tx).await;
    }
}

async fn synthesize_volcano_http(
    cfg: &VolcanoTtsCfg,
    req: &SynthRequest,
    tx: &mpsc::Sender<SynthOut>,
) {
    let req_id = format!(
        "mc_{}_{}",
        crate::app::now_ms(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let payload = json!({
        "app": {
            "appid": cfg.app_id,
            "token": cfg.access_token,
            "cluster": cfg.cluster,
        },
        "user": { "uid": "multicc" },
        "audio": {
            "voice_type": cfg.voice,
            "encoding": "mp3",
            "rate": TTS_SAMPLE_RATE,
        },
        "request": {
            "reqid": req_id,
            "text": req.text,
            "text_type": "plain",
            "operation": "query",
        },
    });

    let client = match tts_http_client(is_loopback_url(&cfg.url)) {
        Ok(c) => c,
        Err(error) => {
            let msg = format!("Volcano TTS client error: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_client_error",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let resp = match tokio::time::timeout(
        HTTP_HEADERS_TIMEOUT,
        client
            .post(&cfg.url)
            .header("Authorization", format!("Bearer;{}", cfg.access_token))
            .header("Content-Type", "application/json")
            .json(&payload)
            .send(),
    )
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(error)) => {
            let msg = format!("Volcano TTS request failed: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_unreachable",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
        Err(_) => {
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_timeout",
                    "Volcano TTS request timed out",
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let status = resp.status();
    let text_body = match resp.text().await {
        Ok(t) => t,
        Err(error) => {
            let msg = format!("Volcano TTS read failed: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_read_error",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    if !status.is_success() {
        let snippet: String = text_body.chars().take(200).collect();
        let msg = format!("Volcano TTS failed: {} - {snippet}", status.as_u16());
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_failed",
                &msg,
                req.seq.as_ref(),
            )))
            .await;
        return;
    }

    let parsed: Value = match serde_json::from_str(&text_body) {
        Ok(v) => v,
        Err(error) => {
            let msg = format!("Volcano TTS invalid JSON: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_invalid_response",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let code = parsed.get("code").and_then(Value::as_i64).unwrap_or(3000);
    if code != 3000 {
        let detail = parsed
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown error");
        let msg = format!("Volcano TTS error ({code}): {detail}");
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_error",
                &msg,
                req.seq.as_ref(),
            )))
            .await;
        return;
    }

    let Some(b64) = parsed
        .get("data")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_empty",
                "Volcano TTS returned empty audio",
                req.seq.as_ref(),
            )))
            .await;
        return;
    };

    let audio_bytes = match STANDARD.decode(b64) {
        Ok(bytes) => bytes,
        Err(error) => {
            let msg = format!("Volcano TTS base64 decode failed: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_decode_error",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    if !emit_start_frames(tx, "volcano", "mp3", TTS_SAMPLE_RATE, req.seq.as_ref()).await {
        return;
    }

    for chunk in audio_bytes.chunks(AUDIO_CHUNK_SIZE) {
        if tx.send(SynthOut::Binary(chunk.to_vec())).await.is_err() {
            return;
        }
    }

    emit_end_frames(tx, "volcano", req.seq.as_ref()).await;
}

async fn dial_upstream_ws(
    url_str: &str,
    headers: &[(&str, &str)],
) -> Result<WebSocketStream<Box<dyn Io>>, String> {
    let parsed = url::Url::parse(url_str).map_err(|e| format!("invalid websocket URL: {e}"))?;
    let tls = match parsed.scheme() {
        "wss" => true,
        "ws" => false,
        other => return Err(format!("unsupported websocket scheme: {other}")),
    };
    let host = parsed
        .host_str()
        .ok_or_else(|| "websocket URL missing host".to_owned())?
        .to_owned();
    let port = parsed
        .port_or_known_default()
        .unwrap_or(if tls { 443 } else { 80 });

    let tcp = open_tcp_possibly_proxied(&host, port, url_str).await?;
    let _ = tcp.set_nodelay(true);

    let io: Box<dyn Io> = if tls {
        let tls_stream = tokio::time::timeout(
            WS_CONNECT_TIMEOUT,
            crate::ws_tls::connect(tcp, host.trim_matches(['[', ']'])),
        )
        .await
        .map_err(|_| format!("TLS handshake timed out ({host})"))?
        .map_err(|reason| format!("TLS handshake failed ({host}): {reason}"))?;
        Box::new(tls_stream)
    } else {
        Box::new(tcp)
    };

    let mut req = parsed
        .as_str()
        .into_client_request()
        .map_err(|e| format!("invalid websocket request: {e}"))?;
    for (name, value) in headers {
        let hn = HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| format!("invalid header name {name}: {e}"))?;
        let hv = HeaderValue::from_str(value)
            .map_err(|e| format!("invalid header value for {name}: {e}"))?;
        req.headers_mut().insert(hn, hv);
    }

    let (ws, _) = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        tokio_tungstenite::client_async_with_config(req, io, Some(ws_chat::config())),
    )
    .await
    .map_err(|_| "WebSocket handshake timed out".to_owned())?
    .map_err(|e| format!("WebSocket handshake failed: {e}"))?;

    Ok(ws)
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
                        WS_CONNECT_TIMEOUT,
                        TcpStream::connect((proxy_host.trim_matches(['[', ']']), proxy_port)),
                    )
                    .await
                    .map_err(|_| format!("proxy connect timed out ({proxy_host}:{proxy_port})"))?
                    .map_err(|e| {
                        format!("proxy connect failed ({proxy_host}:{proxy_port}): {e}")
                    })?;
                    let target_authority = format!("{host}:{port}");
                    let mut connect_req = format!(
                        "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\nProxy-Connection: Keep-Alive\r\n"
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
                        .map_err(|e| format!("proxy CONNECT write failed: {e}"))?;

                    let mut buf = Vec::with_capacity(512);
                    let mut byte = [0u8; 1];
                    while !buf.ends_with(b"\r\n\r\n") && buf.len() < 8192 {
                        let n = tokio::time::timeout(WS_CONNECT_TIMEOUT, stream.read(&mut byte))
                            .await
                            .map_err(|_| "proxy CONNECT response timed out".to_owned())?
                            .map_err(|e| format!("proxy CONNECT read failed: {e}"))?;
                        if n == 0 {
                            return Err("proxy closed connection during CONNECT".to_owned());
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
                        return Err(format!("proxy CONNECT rejected with HTTP {status}"));
                    }
                    return Ok(stream);
                }
            }
        }
    }

    tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        TcpStream::connect((host.trim_matches(['[', ']']), port)),
    )
    .await
    .map_err(|_| format!("connect timed out ({host}:{port})"))?
    .map_err(|e| format!("connect failed ({host}:{port}): {e}"))
}

async fn synthesize_volcano_ws(
    cfg: &VolcanoTtsCfg,
    req: &SynthRequest,
    tx: &mpsc::Sender<SynthOut>,
) {
    let auth_header = format!("Bearer;{}", cfg.access_token);
    let mut ws = match dial_upstream_ws(&cfg.url, &[("Authorization", auth_header.as_str())]).await
    {
        Ok(ws) => ws,
        Err(error) => {
            let msg = format!("Volcano TTS connection error: {error}");
            let _ = tx
                .send(SynthOut::Text(error_json(
                    "volcano_tts_unreachable",
                    &msg,
                    req.seq.as_ref(),
                )))
                .await;
            return;
        }
    };

    let req_id = format!(
        "mc_{}_{}",
        crate::app::now_ms(),
        TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let init_msg = json!({
        "app": { "appid": cfg.app_id, "token": cfg.access_token, "cluster": cfg.cluster },
        "user": { "uid": "multicc" },
        "audio": { "voice_type": cfg.voice, "format": "pcm", "rate": TTS_SAMPLE_RATE },
        "request": { "reqid": req_id, "operation": "query", "text": req.text, "text_type": "plain" },
    });
    if ws
        .send(Message::Text(init_msg.to_string().into()))
        .await
        .is_err()
    {
        let _ = tx
            .send(SynthOut::Text(error_json(
                "volcano_tts_send_failed",
                "Volcano TTS failed to send query",
                req.seq.as_ref(),
            )))
            .await;
        return;
    }

    if !emit_start_frames(tx, "volcano", "pcm", TTS_SAMPLE_RATE, req.seq.as_ref()).await {
        let _ = ws.close(None).await;
        return;
    }

    while let Some(frame) = ws.next().await {
        match frame {
            Ok(Message::Binary(bytes)) if !bytes.is_empty() => {
                if tx.send(SynthOut::Binary(bytes.to_vec())).await.is_err() {
                    let _ = ws.close(None).await;
                    return;
                }
            }
            Ok(Message::Ping(payload)) => {
                let _ = ws.send(Message::Pong(payload)).await;
            }
            Ok(Message::Close(_)) => break,
            Err(error) => {
                let msg = format!("Volcano TTS stream error: {error}");
                let _ = tx
                    .send(SynthOut::Text(error_json(
                        "volcano_tts_stream_error",
                        &msg,
                        req.seq.as_ref(),
                    )))
                    .await;
                return;
            }
            _ => {}
        }
    }

    emit_end_frames(tx, "volcano", req.seq.as_ref()).await;
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_ws_matches_tts_paths_only() {
        assert!(claims_ws("/ws/tts"));
        assert!(claims_ws("/ws/tts/"));
        assert!(claims_ws("/WS/TTS"));
        assert!(!claims_ws("/ws/voice"));
        assert!(!claims_ws("/ws/tts/extra"));
    }

    #[test]
    fn helpers_sanitize_rate_and_openai_url() {
        assert_eq!(sanitize_edge_rate(None), "+0%");
        assert_eq!(sanitize_edge_rate(Some("+15%")), "+15%");
        assert_eq!(sanitize_edge_rate(Some("-10%")), "-10%");
        assert_eq!(sanitize_edge_rate(Some("+10%; rm -rf /")), "+0%");

        assert_eq!(
            normalize_openai_tts_url("https://api.openai.com/v1"),
            "https://api.openai.com/v1/audio/speech"
        );
        assert_eq!(
            normalize_openai_tts_url("https://api.openai.com/v1/audio/speech"),
            "https://api.openai.com/v1/audio/speech"
        );
    }
}
