//! Codex official-account dictation transcription.
//!
//! Talks to the ChatGPT backend `POST /backend-api/transcribe` endpoint with a
//! logged-in Codex OAuth account (the same endpoint Codex CLI uses for its
//! dictation fallback). Credentials stay inside the server: voice settings only
//! store an account id, and every request is built from the account's
//! `auth.json` (refreshed through the shared account refresh path when needed).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use multicc_core::official_accounts::Vendor;
use multicc_core::provider_credentials;
use serde_json::{json, Value};

use super::settings::VoiceSettingsStore;
use crate::app::App;

pub const SETTING_KEY: &str = "CODEX_TRANSCRIBE_ACCOUNT_ID";
pub const DEFAULT_BASE_URL: &str = "https://chatgpt.com/backend-api";
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(45);
const MULTIPART_BOUNDARY: &str = "----MultiCCCodexTranscribeBoundary7f9a";

#[derive(Debug, Clone)]
pub struct CodexTranscribeError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl CodexTranscribeError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CodexTranscribeAuth {
    pub access_token: String,
    pub account_id: String,
    /// `""` means the local Codex CLI login (`~/.codex/auth.json`), otherwise
    /// the 16-hex id of a MultiCC official account.
    pub account_ref: String,
}

#[derive(Debug, Clone)]
pub struct CodexTranscribeTarget {
    pub endpoint: String,
    pub auth: CodexTranscribeAuth,
    pub client: reqwest::Client,
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Resolve the configured account ref to a concrete `auth.json` location:
/// explicit 16-hex official account id → that account; `"global"` → the CLI
/// login; empty → the currently selected Codex official account (falling back
/// to the CLI login when none is selected).
pub fn configured_account_ref(settings: &VoiceSettingsStore, data_root: &Path) -> String {
    let raw = settings.effective_env(SETTING_KEY).unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("global") {
        return String::new();
    }
    if multicc_core::official_accounts::valid_id(trimmed) {
        return trimmed.to_string();
    }
    multicc_core::official_accounts::selected(data_root, Vendor::Codex)
        .ok()
        .filter(|id| id != "global" && multicc_core::official_accounts::valid_id(id))
        .unwrap_or_default()
}

fn read_auth_sync(home: &Path, account_ref: &str) -> Value {
    let file = multicc_core::account_subscription::codex_auth_file(home, account_ref);
    multicc_core::official_accounts::credential(&file, "readJson", None, false, None)
        .unwrap_or(Value::Null)
}

async fn read_auth_async(home: &Path, account_ref: &str) -> Value {
    let home = home.to_path_buf();
    let account_ref = account_ref.to_owned();
    tokio::task::spawn_blocking(move || read_auth_sync(&home, &account_ref))
        .await
        .unwrap_or(Value::Null)
}

/// Mirrors `provider_relay`'s Codex credential parsing, including the JWT
/// account-id fallback for auth files without `tokens.account_id`.
fn parse_codex_auth(auth: &Value, now: f64) -> Result<(String, String), &'static str> {
    let cred = provider_credentials::codex_credential(auth, now);
    if cred["ok"] == true {
        let access_token = cred["accessToken"].as_str().unwrap_or_default().to_owned();
        let account_id = cred["accountId"].as_str().unwrap_or_default().to_owned();
        if !access_token.is_empty() && !account_id.is_empty() {
            return Ok((access_token, account_id));
        }
    }
    let reason = cred["reason"].as_str().unwrap_or("credential_unreadable");
    if reason == "access_token_expired" {
        return Err("access_token_expired");
    }
    if reason == "account_id_missing" {
        if let Some(access) = auth["tokens"]["access_token"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let claims = provider_credentials::jwt(access);
            if let Some(acct) = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let expired = claims["exp"]
                    .as_f64()
                    .is_some_and(|exp| exp != 0.0 && exp * 1000.0 <= now);
                if expired {
                    return Err("access_token_expired");
                }
                return Ok((access.to_owned(), acct.to_owned()));
            }
        }
    }
    if auth.is_null() || auth.get("tokens").is_none() {
        return Err("credential_missing");
    }
    Err(match reason {
        "access_token_missing" => "access_token_missing",
        "account_id_missing" => "account_id_missing",
        _ => "credential_unreadable",
    })
}

/// Readiness snapshot exposed as `asr.status.codex` and used by auto selection.
/// Only a currently valid token counts as ready; an explicitly selected
/// `codex` provider still refreshes an expired token on its first turn.
pub fn status(settings: &VoiceSettingsStore, data_root: &Path, home: &Path) -> Value {
    let account_ref = configured_account_ref(settings, data_root);
    let auth = read_auth_sync(home, &account_ref);
    let (ready, reason) = match parse_codex_auth(&auth, now_ms()) {
        Ok(_) => (true, Value::Null),
        Err(reason) => (false, Value::String(reason.to_string())),
    };
    json!({
        "ready": ready,
        "accountId": if account_ref.is_empty() { "global".to_string() } else { account_ref },
        "reason": reason,
    })
}

pub fn is_ready(settings: &VoiceSettingsStore, data_root: &Path, home: &Path) -> bool {
    status(settings, data_root, home)["ready"].as_bool() == Some(true)
}

fn auth_error(reason: &'static str) -> CodexTranscribeError {
    match reason {
        "access_token_expired" => CodexTranscribeError::new(
            401,
            "codex_transcribe_auth_expired",
            "Codex 官方账号登录已过期，请重新登录后再试",
        ),
        _ => CodexTranscribeError::new(
            401,
            "codex_transcribe_not_configured",
            "未找到可用的 Codex 官方账号：请在语音设置中选择已登录的 Codex 官方账号",
        ),
    }
}

pub async fn ensure_auth(app: &Arc<App>) -> Result<CodexTranscribeAuth, CodexTranscribeError> {
    let settings = Arc::clone(&app.voice_native.settings);
    let data_root = app.data_root.clone();
    let account_ref = tokio::task::spawn_blocking(move || configured_account_ref(&settings, &data_root))
        .await
        .unwrap_or_default();
    let auth = read_auth_async(&app.home_dir, &account_ref).await;
    if let Ok((access_token, account_id)) = parse_codex_auth(&auth, now_ms()) {
        return Ok(CodexTranscribeAuth {
            access_token,
            account_id,
            account_ref,
        });
    }
    let final_auth = if matches!(parse_codex_auth(&auth, now_ms()), Err("access_token_expired")) {
        let _ = crate::app::account_routes::refresh_account(app, Vendor::Codex, &account_ref, true)
            .await;
        read_auth_async(&app.home_dir, &account_ref).await
    } else {
        auth
    };
    if let Ok((access_token, account_id)) = parse_codex_auth(&final_auth, now_ms()) {
        return Ok(CodexTranscribeAuth {
            access_token,
            account_id,
            account_ref,
        });
    }
    let reason = parse_codex_auth(&final_auth, now_ms())
        .err()
        .unwrap_or("credential_missing");
    Err(auth_error(reason))
}

/// Canonical mime + filename extension accepted by the ChatGPT transcribe
/// endpoint (matches Codex backend-client's `transcribe_audio`).
pub fn canonical_audio_mime(raw: &str) -> Option<(&'static str, &'static str)> {
    let base = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match base.as_str() {
        "audio/wav" | "audio/x-wav" | "audio/wave" | "audio/vnd.wave" => Some(("audio/wav", "wav")),
        "audio/mpeg" | "audio/mp3" => Some(("audio/mpeg", "mp3")),
        "audio/mp4" | "audio/m4a" | "audio/x-m4a" => Some(("audio/mp4", "m4a")),
        "audio/webm" => Some(("audio/webm", "webm")),
        "audio/ogg" | "audio/opus" => Some(("audio/ogg", "ogg")),
        _ => None,
    }
}

/// Detect the container from magic bytes when clients omit a usable mime.
pub fn detect_audio_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE" {
        return Some("audio/wav");
    }
    if bytes.starts_with(b"\x1aE\xdf\xa3") {
        return Some("audio/webm");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return Some("audio/mp4");
    }
    if bytes.starts_with(b"OggS") {
        return Some("audio/ogg");
    }
    if bytes.starts_with(b"ID3")
        || (bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)
    {
        return Some("audio/mpeg");
    }
    None
}

/// One multipart part named `file`, exactly like Codex backend-client sends it.
fn build_codex_multipart(mime: &str, ext: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let mut body = Vec::with_capacity(bytes.len() + 256);
    body.extend_from_slice(
        format!(
            "--{MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{MULTIPART_BOUNDARY}--\r\n").as_bytes());
    (
        format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}"),
        body,
    )
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .is_some_and(|host| {
            host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "[::1]"
        })
}

async fn build_http_client(app: &App, endpoint: &str) -> Result<reqwest::Client, String> {
    static CLIENTS: LazyLock<Mutex<HashMap<String, reqwest::Client>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    let loopback = is_loopback_url(endpoint);
    let proxy_opt = if loopback {
        None
    } else if let Ok(parsed) = url::Url::parse(endpoint) {
        app.outbound
            .proxy_for_url(&parsed)
            .await
            .ok()
            .map(|proxy| proxy.trim().to_string())
            .filter(|proxy| !proxy.is_empty())
    } else {
        None
    };
    let key = if loopback {
        "loopback".to_string()
    } else if let Some(ref proxy) = proxy_opt {
        format!("proxy:{proxy}")
    } else {
        "system".to_string()
    };
    if let Some(found) = CLIENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&key)
        .cloned()
    {
        return Ok(found);
    }
    let mut builder = reqwest::Client::builder()
        .timeout(TRANSCRIBE_TIMEOUT)
        .user_agent("codex_cli_rs/multicc-relay");
    if loopback {
        builder = builder.no_proxy();
    } else if let Some(ref trimmed) = proxy_opt {
        if let Ok(proxy) = reqwest::Proxy::all(trimmed) {
            builder = builder.proxy(proxy);
        }
    }
    let built = builder.build().map_err(|error| error.to_string())?;
    let mut cache = CLIENTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= 16 {
        cache.clear();
    }
    Ok(cache.entry(key).or_insert(built).clone())
}

fn upstream_detail(body: &str) -> String {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let raw = parsed
        .as_ref()
        .and_then(|value| {
            value
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| value.get("message").and_then(Value::as_str))
                .or_else(|| value.get("error").and_then(Value::as_str))
        })
        .unwrap_or(body);
    let cleaned: String = raw
        .chars()
        .map(|ch| if ch == '\r' || ch == '\n' { ' ' } else { ch })
        .filter(|ch| !ch.is_control())
        .take(180)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.contains("Bearer ")
        || trimmed.contains("http://")
        || trimmed.contains("https://")
        || trimmed.contains("/Users/")
        || trimmed.contains("/home/")
    {
        return String::new();
    }
    trimmed.to_string()
}

fn upstream_error(status: u16, body: &str) -> CodexTranscribeError {
    let (code, base) = match status {
        404 | 405 | 501 => (
            "codex_transcribe_not_implemented",
            format!("Codex 官方账号转写接口未实现或不可用（HTTP {status}）"),
        ),
        401 | 403 => (
            "codex_transcribe_unauthorized",
            format!("Codex 官方账号无权访问转写接口（HTTP {status}）"),
        ),
        429 => (
            "codex_transcribe_rate_limited",
            "Codex 官方账号转写被限流（HTTP 429）".to_string(),
        ),
        _ => (
            "codex_transcribe_upstream_rejected",
            format!("Codex 官方账号转写失败（HTTP {status}）"),
        ),
    };
    let detail = if matches!(status, 401 | 403) {
        String::new()
    } else {
        upstream_detail(body)
    };
    let message = if detail.is_empty() {
        base
    } else {
        format!("{base}：{detail}")
    };
    CodexTranscribeError::new(502, code, message)
}

pub async fn prepare(app: &Arc<App>) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    let auth = ensure_auth(app).await?;
    let base = std::env::var("CODEX_TRANSCRIBE_BASE_URL")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
    let endpoint = format!("{}/transcribe", base.trim_end_matches('/'));
    let client = build_http_client(app, &endpoint).await.map_err(|error| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_client_error",
            format!("创建 Codex 转写客户端失败: {error}"),
        )
    })?;
    Ok(CodexTranscribeTarget {
        endpoint,
        auth,
        client,
    })
}

pub async fn transcribe_target_audio(
    target: &CodexTranscribeTarget,
    mime: &str,
    bytes: &[u8],
) -> Result<String, CodexTranscribeError> {
    let Some((mime, ext)) = canonical_audio_mime(mime) else {
        return Err(CodexTranscribeError::new(
            400,
            "codex_transcribe_unsupported_audio",
            "不支持的音频格式，支持 wav / mp3 / m4a / webm / ogg",
        ));
    };
    let (content_type, body) = build_codex_multipart(mime, ext, bytes);
    let response = target
        .client
        .post(&target.endpoint)
        .header(
            "Authorization",
            format!("Bearer {}", target.auth.access_token),
        )
        .header("ChatGPT-Account-Id", &target.auth.account_id)
        .header("originator", "codex_cli_rs")
        .header("Accept", "application/json")
        .header("Content-Type", content_type)
        .body(body)
        .send()
        .await
        .map_err(|error| {
            CodexTranscribeError::new(
                502,
                "codex_transcribe_upstream_unreachable",
                format!("Codex 转写上游不可达: {error}"),
            )
        })?;
    let status = response.status();
    let text = response.text().await.map_err(|error| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_upstream_read_error",
            format!("读取 Codex 转写结果失败: {error}"),
        )
    })?;
    if !status.is_success() {
        return Err(upstream_error(status.as_u16(), &text));
    }
    let parsed = serde_json::from_str::<Value>(&text).map_err(|_| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_invalid_response",
            "Codex 转写返回格式异常",
        )
    })?;
    let transcript = parsed
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CodexTranscribeError::new(
                502,
                "codex_transcribe_invalid_response",
                "Codex 转写返回缺少 text 字段",
            )
        })?;
    Ok(transcript.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-codex-transcribe-{label}-{}-{}",
            std::process::id(),
            crate::app::now_ms()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn account_ref_prefers_explicit_id_then_selection_then_global() {
        let dir = unique_temp_dir("account-ref");
        let settings = VoiceSettingsStore::new(&dir, &dir, &dir);
        assert_eq!(configured_account_ref(&settings, &dir), "");
        assert_eq!(configured_account_ref(&settings, &dir), "");

        // Selection file points at an official account.
        std::fs::write(
            dir.join("official-provider-selection.json"),
            r#"{"codex":"0123456789abcdef"}"#,
        )
        .unwrap();
        assert_eq!(
            configured_account_ref(&settings, &dir),
            "0123456789abcdef"
        );

        // Explicit setting wins over selection.
        let mut updates = serde_json::Map::new();
        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("fedcba9876543210".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        assert_eq!(
            configured_account_ref(&settings, &dir),
            "fedcba9876543210"
        );

        // "global" maps to the CLI auth file (empty ref).
        updates.insert(SETTING_KEY.to_string(), Value::String("global".to_string()));
        settings.apply_settings(&updates).unwrap();
        assert_eq!(configured_account_ref(&settings, &dir), "");

        // Invalid values fall back to selection, never become a path.
        updates.insert(SETTING_KEY.to_string(), Value::String("../evil".to_string()));
        let _ = settings.apply_settings(&updates);
        assert_eq!(
            configured_account_ref(&settings, &dir),
            "0123456789abcdef"
        );
    }

    #[test]
    fn multipart_matches_codex_backend_client_shape() {
        let (content_type, body) = build_codex_multipart("audio/wav", "wav", b"AB");
        assert_eq!(
            content_type,
            format!("multipart/form-data; boundary={MULTIPART_BOUNDARY}")
        );
        let expected = [
            format!("--{MULTIPART_BOUNDARY}\r\n").as_bytes(),
            b"Content-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\n",
            b"Content-Type: audio/wav\r\n\r\n",
            b"AB",
            format!("\r\n--{MULTIPART_BOUNDARY}--\r\n").as_bytes(),
        ]
        .concat();
        assert_eq!(body, expected);
    }

    #[test]
    fn mime_normalization_and_magic_detection() {
        assert_eq!(
            canonical_audio_mime("audio/webm;codecs=opus"),
            Some(("audio/webm", "webm"))
        );
        assert_eq!(canonical_audio_mime("audio/x-m4a"), Some(("audio/mp4", "m4a")));
        assert_eq!(canonical_audio_mime("text/plain"), None);
        assert_eq!(detect_audio_mime(b"RIFF\0\0\0\0WAVEfmt "), Some("audio/wav"));
        assert_eq!(detect_audio_mime(b"\x1aE\xdf\xa3rest"), Some("audio/webm"));
        assert_eq!(detect_audio_mime(b"\0\0\0\x18ftypM4A "), Some("audio/mp4"));
        assert_eq!(detect_audio_mime(b"OggS...."), Some("audio/ogg"));
        assert_eq!(detect_audio_mime(b"ID3\x04"), Some("audio/mpeg"));
        assert_eq!(detect_audio_mime(b"plain"), None);
    }

    #[test]
    fn upstream_errors_distinguish_not_implemented() {
        let error = upstream_error(404, r#"{"error":{"message":"not found"}}"#);
        assert_eq!(error.code, "codex_transcribe_not_implemented");
        assert!(error.message.contains("HTTP 404"));
        let error = upstream_error(401, r#"{"error":{"message":"token secret"}}"#);
        assert_eq!(error.code, "codex_transcribe_unauthorized");
        assert!(!error.message.contains("secret"));
    }

    async fn mock_http_once(
        status_line: &'static str,
        response_body: &'static str,
    ) -> (String, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break raw.len();
                }
                raw.extend_from_slice(&buf[..n]);
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break pos + 4;
                }
            };
            let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
            let content_length = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while raw.len() < header_end + content_length {
                let n = stream.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response_body.len(),
                response_body
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            raw
        });
        (format!("http://{addr}/transcribe"), handle)
    }

    fn test_target(endpoint: String) -> CodexTranscribeTarget {
        CodexTranscribeTarget {
            endpoint,
            auth: CodexTranscribeAuth {
                access_token: "test-token".to_string(),
                account_id: "test-account".to_string(),
                account_ref: String::new(),
            },
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
        }
    }

    #[tokio::test]
    async fn transcribe_posts_multipart_with_codex_auth_headers() {
        let (endpoint, server) =
            mock_http_once("200 OK", r#"{"text":"  hello codex  "}"#).await;
        let target = test_target(endpoint);
        let text = transcribe_target_audio(&target, "audio/wav", b"RIFFDATA")
            .await
            .unwrap();
        assert_eq!(text, "hello codex");
        let raw = server.await.unwrap();
        let text_raw = String::from_utf8_lossy(&raw).to_string();
        assert!(text_raw.starts_with("POST /transcribe HTTP/1.1\r\n"));
        let lower = text_raw.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer test-token"));
        assert!(lower.contains("chatgpt-account-id: test-account"));
        assert!(lower.contains("content-type: multipart/form-data; boundary="));
        assert!(text_raw.contains("filename=\"audio.wav\""));
        assert!(text_raw.contains("Content-Type: audio/wav"));
        assert!(text_raw.contains("RIFFDATA"));
    }

    #[tokio::test]
    async fn transcribe_maps_404_to_not_implemented() {
        let (endpoint, server) = mock_http_once("404 Not Found", r#"{"error":"missing"}"#).await;
        let target = test_target(endpoint);
        let error = transcribe_target_audio(&target, "audio/wav", b"RIFFDATA")
            .await
            .unwrap_err();
        assert_eq!(error.code, "codex_transcribe_not_implemented");
        assert!(error.message.contains("HTTP 404"));
        let _ = server.await;
    }
}
