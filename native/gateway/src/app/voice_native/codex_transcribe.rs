//! Codex dictation transcription for every Codex account/line.
//!
//! Two upstream shapes are supported behind one voice setting:
//! * official ChatGPT OAuth accounts (and the local Codex CLI login) call
//!   `POST https://chatgpt.com/backend-api/transcribe`;
//! * borrowed/relayed Codex lines call the host's relay voice endpoint
//!   `POST <relay base>/codex-proxy/<providerId>/voice/transcribe` with the
//!   share credential from the imported provider record;
//!
//! API-key and arbitrary custom Codex providers are rejected for direct local
//! selection. A host relay-share request may use the shared line upstream only
//! after its share credential has been validated.
//!
//! Credentials stay inside the server: voice settings only store an account
//! ref (`""`, `"global"`, a 16-hex official account id, or
//! `"provider:<providerId>"`), and every request is built from that account or
//! provider record.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use multicc_core::official_accounts::Vendor;
use multicc_core::provider_catalog_snapshot;
use multicc_core::provider_credentials;
use multicc_core::voice_routes::{codex_provider_ref, parse_codex_provider_ref};
use serde_json::{json, Value};

use super::settings::VoiceSettingsStore;
use crate::app::App;

pub const SETTING_KEY: &str = "CODEX_TRANSCRIBE_ACCOUNT_ID";
pub const DEFAULT_BASE_URL: &str = "https://chatgpt.com/backend-api";
pub const DEFAULT_MODEL: &str = "gpt-4o-mini-transcribe";
pub const RELAY_VOICE_TAIL: &str = "voice/transcribe";
const TRANSCRIBE_TIMEOUT: Duration = Duration::from_secs(45);
const MULTIPART_BOUNDARY: &str = "----MultiCCCodexTranscribeBoundary7f9a";
const OPENAI_MULTIPART_BOUNDARY: &str = "----MultiCCOpenAiTranscribeBoundary3b1c";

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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexSelection {
    /// Empty string means the local Codex CLI login (`~/.codex/auth.json`),
    /// otherwise a 16-hex MultiCC official account id.
    Official(String),
    /// A Codex provider/line id from the provider store. Only official shared
    /// relay records are accepted for transcription.
    Provider(String),
}

#[derive(Debug, Clone)]
pub struct CodexTranscribeAuth {
    pub access_token: String,
    pub account_id: String,
    /// `""` means the local Codex CLI login (`~/.codex/auth.json`), otherwise
    /// the 16-hex id of a MultiCC official account.
    pub account_ref: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectTranscribeApi {
    CodexBackend,
    OpenAiAudio,
}

#[derive(Debug, Clone)]
pub struct DirectTranscribeCandidate {
    endpoint: String,
    api: DirectTranscribeApi,
    api_key: String,
    account_id: String,
    model: String,
}

#[derive(Debug, Clone)]
pub enum CodexTranscribeTarget {
    Official {
        endpoint: String,
        auth: CodexTranscribeAuth,
        client: reqwest::Client,
    },
    Relay {
        endpoint: String,
        auth_token: String,
        client: reqwest::Client,
    },
    Custom {
        candidates: Vec<DirectTranscribeCandidate>,
        client: reqwest::Client,
        provider_id: String,
    },
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as f64)
        .unwrap_or(0.0)
}

/// Resolve the configured ref to either an official account ref or a provider
/// id. Explicit values win; empty/invalid values follow the currently selected
/// official account (falling back to the CLI login when none is selected).
pub fn configured_selection(settings: &VoiceSettingsStore, data_root: &Path) -> CodexSelection {
    let raw = settings.effective_env(SETTING_KEY).unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("global") {
        return CodexSelection::Official(String::new());
    }
    if multicc_core::official_accounts::valid_id(trimmed) {
        return CodexSelection::Official(trimmed.to_string());
    }
    if let Some(provider_id) = parse_codex_provider_ref(trimmed) {
        return CodexSelection::Provider(provider_id.to_string());
    }
    let selected = multicc_core::official_accounts::selected(data_root, Vendor::Codex)
        .ok()
        .filter(|id| id != "global" && multicc_core::official_accounts::valid_id(id))
        .unwrap_or_default();
    CodexSelection::Official(selected)
}

/// String form of [`configured_selection`] stored in `asr.status.codex`.
pub fn configured_account_ref(settings: &VoiceSettingsStore, data_root: &Path) -> String {
    match configured_selection(settings, data_root) {
        CodexSelection::Official(account_ref) => account_ref,
        CodexSelection::Provider(provider_id) => codex_provider_ref(&provider_id),
    }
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

fn settings_config(record: &Value) -> Value {
    match record.get("settingsConfig") {
        Some(Value::String(raw)) => serde_json::from_str(raw).unwrap_or_else(|_| json!({})),
        Some(value @ Value::Object(_)) => value.clone(),
        _ => json!({}),
    }
}

fn pick_string(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
        .to_owned()
}

/// Extract the API key / share credential stored on a custom Codex provider
/// record (same precedence as the provider relay upstream config).
fn extract_provider_token(record: &Value) -> String {
    let cfg = settings_config(record);
    let candidates = [
        cfg.get("proxyTarget")
            .and_then(|target| target.get("apiKey")),
        cfg.pointer("/auth/OPENAI_API_KEY"),
        cfg.pointer("/auth/tokens/access_token"),
        record.get("apiKey"),
        record.get("authToken"),
        cfg.pointer("/env/OPENAI_API_KEY"),
    ];
    for candidate in candidates {
        let token = pick_string(candidate);
        if !token.is_empty() {
            return token;
        }
    }
    String::new()
}

fn extract_provider_account_id(record: &Value) -> String {
    let cfg = settings_config(record);
    for candidate in [
        cfg.pointer("/auth/tokens/account_id"),
        cfg.pointer("/auth/account_id"),
        cfg.pointer("/auth/tokens/accountId"),
    ] {
        let account = pick_string(candidate);
        if !account.is_empty() {
            return account;
        }
    }
    String::new()
}

fn record_base_url(record: &Value) -> String {
    let base = provider_catalog_snapshot::provider_base_url(record);
    if !base.trim().is_empty() {
        return base.trim().to_owned();
    }
    let cfg = settings_config(record);
    for candidate in [
        record.get("baseUrl"),
        cfg.get("baseUrl"),
        cfg.pointer("/env/OPENAI_BASE_URL"),
    ] {
        let value = pick_string(candidate);
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

pub fn is_official_record(record: &Value, provider_id: &str) -> bool {
    record["builtinOfficial"] == true
        || multicc_core::provider_catalog::official_codex(record)
        || provider_id == "codex-official"
        || provider_id.starts_with("codex-official-")
        || provider_id.starts_with("codex-acct-")
}

fn official_account_ref_for_record(
    record: Option<&Value>,
    provider_id: &str,
    data_root: &Path,
) -> String {
    if let Some(record) = record {
        let cfg = settings_config(record);
        if let Some(id) = cfg
            .pointer("/officialAccount/id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| multicc_core::official_accounts::valid_id(id))
        {
            return id.to_owned();
        }
    }
    for prefix in ["codex-official-", "codex-acct-"] {
        if let Some(id) = provider_id.strip_prefix(prefix) {
            if multicc_core::official_accounts::valid_id(id) {
                return id.to_owned();
            }
        }
    }
    multicc_core::official_accounts::selected(data_root, Vendor::Codex)
        .ok()
        .filter(|id| id != "global" && multicc_core::official_accounts::valid_id(id))
        .unwrap_or_default()
}

/// Normalized relay voice endpoint for a borrowed Codex line, if `base_url`
/// points at another MultiCC's `/codex-proxy/<providerId>` relay route.
pub fn relay_voice_endpoint(base_url: &str) -> Option<String> {
    let route = multicc_core::provider_registry::relay_route_from_base_url(Some(&Value::String(
        base_url.trim().to_owned(),
    )))?;
    if route["appType"].as_str() != Some("codex") {
        return None;
    }
    let url = route["url"].as_str()?.trim_end_matches('/');
    if url.is_empty() {
        return None;
    }
    Some(format!("{url}/{RELAY_VOICE_TAIL}"))
}

fn lookup_codex_record(data_root: &Path, home: &Path, provider_id: &str) -> Option<Value> {
    multicc_core::provider_catalog::lookup(data_root, home, "codex", provider_id)
        .ok()
        .flatten()
}

fn official_auth_status(home: &Path, account_ref: &str) -> (bool, Value) {
    let auth = read_auth_sync(home, account_ref);
    match parse_codex_auth(&auth, now_ms()) {
        Ok(_) => (true, Value::Null),
        Err(reason) => (false, Value::String(reason.to_string())),
    }
}

fn provider_status(data_root: &Path, home: &Path, provider_id: &str) -> Value {
    let account_ref = codex_provider_ref(provider_id);
    let Some(record) = lookup_codex_record(data_root, home, provider_id) else {
        return json!({
            "ready": false,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "provider",
            "reason": "provider_not_found",
        });
    };
    if record.get("virtual").is_some_and(Value::is_object) {
        return json!({
            "ready": false,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "virtual",
            "reason": "provider_virtual_unsupported",
        });
    }
    if is_official_record(&record, provider_id) {
        let resolved = official_account_ref_for_record(Some(&record), provider_id, data_root);
        let (ready, reason) = official_auth_status(home, &resolved);
        return json!({
            "ready": ready,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "official",
            "resolvedAccountId": if resolved.is_empty() { "global" } else { resolved.as_str() },
            "reason": reason,
        });
    }
    let base_url = record_base_url(&record);
    if base_url.is_empty() {
        return json!({
            "ready": false,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "provider",
            "reason": "provider_base_url_missing",
        });
    }
    let token = extract_provider_token(&record);
    let relay = relay_voice_endpoint(&base_url).is_some();
    if !relay {
        return json!({
            "ready": false,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "provider",
            "reason": "provider_requires_chatgpt_oauth",
        });
    }
    if relay && token.is_empty() {
        return json!({
            "ready": false,
            "accountId": account_ref,
            "providerId": provider_id,
            "kind": "relay",
            "reason": "provider_credential_missing",
        });
    }
    json!({
        "ready": true,
        "accountId": account_ref,
        "providerId": provider_id,
        "kind": if relay { "relay" } else { "provider" },
        "reason": Value::Null,
    })
}

/// Readiness snapshot exposed as `asr.status.codex` and used by auto selection.
/// Official entries require a currently valid token; an explicitly selected
/// official or line still refreshes an expired official token on first turn.
pub fn status(settings: &VoiceSettingsStore, data_root: &Path, home: &Path) -> Value {
    match configured_selection(settings, data_root) {
        CodexSelection::Official(account_ref) => {
            let (ready, reason) = official_auth_status(home, &account_ref);
            json!({
                "ready": ready,
                "accountId": if account_ref.is_empty() { "global".to_string() } else { account_ref },
                "kind": "official",
                "reason": reason,
            })
        }
        CodexSelection::Provider(provider_id) => provider_status(data_root, home, &provider_id),
    }
}

pub fn is_ready(settings: &VoiceSettingsStore, data_root: &Path, home: &Path) -> bool {
    status(settings, data_root, home)["ready"].as_bool() == Some(true)
}

fn auth_error(reason: &'static str) -> CodexTranscribeError {
    match reason {
        "access_token_expired" => CodexTranscribeError::new(
            401,
            "codex_transcribe_auth_expired",
            "Codex 账号登录已过期，请重新登录后再试",
        ),
        _ => CodexTranscribeError::new(
            401,
            "codex_transcribe_not_configured",
            "未找到可用的 Codex 账号：请在语音设置中选择已登录的 Codex 账号或 Codex 线路",
        ),
    }
}

pub async fn ensure_official_auth(
    app: &Arc<App>,
    account_ref: &str,
) -> Result<CodexTranscribeAuth, CodexTranscribeError> {
    let auth = read_auth_async(&app.home_dir, account_ref).await;
    if let Ok((access_token, account_id)) = parse_codex_auth(&auth, now_ms()) {
        return Ok(CodexTranscribeAuth {
            access_token,
            account_id,
            account_ref: account_ref.to_owned(),
        });
    }
    let final_auth = if matches!(
        parse_codex_auth(&auth, now_ms()),
        Err("access_token_expired")
    ) {
        let _ = crate::app::account_routes::refresh_account(app, Vendor::Codex, account_ref, true)
            .await;
        read_auth_async(&app.home_dir, account_ref).await
    } else {
        auth
    };
    if let Ok((access_token, account_id)) = parse_codex_auth(&final_auth, now_ms()) {
        return Ok(CodexTranscribeAuth {
            access_token,
            account_id,
            account_ref: account_ref.to_owned(),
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

fn sanitize_model(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !matches!(ch, '\r' | '\n' | '"'))
        .take(128)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        DEFAULT_MODEL.to_string()
    } else {
        trimmed.to_string()
    }
}

fn default_transcribe_model() -> String {
    sanitize_model(
        &std::env::var("CODEX_TRANSCRIBE_MODEL")
            .ok()
            .unwrap_or_default(),
    )
}

/// OpenAI-compatible `/audio/transcriptions` multipart body (`model` + `file`).
fn build_openai_multipart(mime: &str, ext: &str, model: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let model = sanitize_model(model);
    let mut body = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{OPENAI_MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{model}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{OPENAI_MULTIPART_BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{OPENAI_MULTIPART_BOUNDARY}--\r\n").as_bytes());
    (
        format!("multipart/form-data; boundary={OPENAI_MULTIPART_BOUNDARY}"),
        body,
    )
}

fn normalize_direct_base_url(base: &str) -> String {
    let trimmed = base.trim().trim_end_matches('/');
    if let Some(rest) = trimmed.strip_suffix("/responses") {
        if rest.ends_with("/v1") || rest.starts_with("http") {
            return rest.to_string();
        }
    }
    trimmed.to_string()
}

fn direct_candidates(
    base_url: &str,
    api_key: &str,
    account_id: &str,
) -> Vec<DirectTranscribeCandidate> {
    let base = normalize_direct_base_url(base_url);
    let model = default_transcribe_model();
    let make = |endpoint: String, api: DirectTranscribeApi| DirectTranscribeCandidate {
        endpoint,
        api,
        api_key: api_key.to_owned(),
        account_id: account_id.to_owned(),
        model: model.clone(),
    };
    if base.to_ascii_lowercase().contains("/backend-api") {
        let lower = base.to_ascii_lowercase();
        let mut chat_root = base.clone();
        if lower.ends_with("/codex") {
            let cut = base.len() - "/codex".len();
            chat_root.truncate(cut);
        }
        return vec![
            make(
                format!("{chat_root}/transcribe"),
                DirectTranscribeApi::CodexBackend,
            ),
            make(
                format!("{base}/audio/transcriptions"),
                DirectTranscribeApi::OpenAiAudio,
            ),
        ];
    }
    vec![
        make(
            format!("{base}/audio/transcriptions"),
            DirectTranscribeApi::OpenAiAudio,
        ),
        make(
            format!("{base}/transcribe"),
            DirectTranscribeApi::CodexBackend,
        ),
    ]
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
    let mut cache = CLIENTS.lock().unwrap_or_else(|error| error.into_inner());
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
                .or_else(|| value.get("detail").and_then(Value::as_str))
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
            format!("Codex 转写接口未实现或不可用（HTTP {status}）"),
        ),
        401 | 403 => (
            "codex_transcribe_unauthorized",
            format!("Codex 账号/线路无权访问转写接口（HTTP {status}）"),
        ),
        429 => (
            "codex_transcribe_rate_limited",
            "Codex 转写被限流（HTTP 429）".to_string(),
        ),
        _ => (
            "codex_transcribe_upstream_rejected",
            format!("Codex 转写失败（HTTP {status}）"),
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

fn known_error_code(code: &str) -> Option<&'static str> {
    match code {
        "codex_transcribe_auth_expired" => Some("codex_transcribe_auth_expired"),
        "codex_transcribe_not_configured" => Some("codex_transcribe_not_configured"),
        "codex_transcribe_provider_not_found" => Some("codex_transcribe_provider_not_found"),
        "codex_transcribe_provider_base_url_missing" => {
            Some("codex_transcribe_provider_base_url_missing")
        }
        "codex_transcribe_provider_unsupported" => Some("codex_transcribe_provider_unsupported"),
        "codex_transcribe_requires_chatgpt_oauth" => {
            Some("codex_transcribe_requires_chatgpt_oauth")
        }
        "codex_transcribe_credential_missing" => Some("codex_transcribe_credential_missing"),
        "codex_transcribe_unsupported_audio" => Some("codex_transcribe_unsupported_audio"),
        "codex_transcribe_not_implemented" => Some("codex_transcribe_not_implemented"),
        "codex_transcribe_unauthorized" => Some("codex_transcribe_unauthorized"),
        "codex_transcribe_rate_limited" => Some("codex_transcribe_rate_limited"),
        "codex_transcribe_upstream_rejected" => Some("codex_transcribe_upstream_rejected"),
        "codex_transcribe_upstream_unreachable" => Some("codex_transcribe_upstream_unreachable"),
        "codex_transcribe_upstream_read_error" => Some("codex_transcribe_upstream_read_error"),
        "codex_transcribe_invalid_response" => Some("codex_transcribe_invalid_response"),
        "codex_transcribe_client_error" => Some("codex_transcribe_client_error"),
        "codex_transcribe_payload_too_large" => Some("codex_transcribe_payload_too_large"),
        _ => None,
    }
}

fn status_for_error_code(code: &str) -> u16 {
    match code {
        "codex_transcribe_auth_expired"
        | "codex_transcribe_not_configured"
        | "codex_transcribe_unauthorized"
        | "codex_transcribe_credential_missing" => 401,
        "codex_transcribe_unsupported_audio"
        | "codex_transcribe_provider_base_url_missing"
        | "codex_transcribe_provider_unsupported"
        | "codex_transcribe_requires_chatgpt_oauth" => 400,
        "codex_transcribe_provider_not_found" => 404,
        "codex_transcribe_rate_limited" => 429,
        "codex_transcribe_payload_too_large" => 413,
        _ => 502,
    }
}

fn relay_upstream_error(status: u16, body: &str) -> CodexTranscribeError {
    if let Ok(parsed) = serde_json::from_str::<Value>(body) {
        if let (Some(code), Some(message)) = (
            parsed.get("code").and_then(Value::as_str),
            parsed.get("error").and_then(Value::as_str),
        ) {
            if let Some(static_code) = known_error_code(code) {
                return CodexTranscribeError::new(
                    status_for_error_code(static_code),
                    static_code,
                    message.to_owned(),
                );
            }
        }
    }
    upstream_error(status, body)
}

pub async fn prepare_official_target(
    app: &Arc<App>,
    account_ref: &str,
) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    let auth = ensure_official_auth(app, account_ref).await?;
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
    Ok(CodexTranscribeTarget::Official {
        endpoint,
        auth,
        client,
    })
}

/// Build a target for a concrete Codex provider record on this host. Shared by
/// local voice settings and the `/codex-proxy/<id>/voice/transcribe` relay.
pub async fn prepare_provider_record(
    app: &Arc<App>,
    record: &Value,
    provider_id: &str,
) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    prepare_provider_record_mode(app, record, provider_id, false).await
}

async fn prepare_provider_record_mode(
    app: &Arc<App>,
    record: &Value,
    provider_id: &str,
    allow_shared_relay_upstream: bool,
) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    if is_official_record(record, provider_id) {
        let account_ref =
            official_account_ref_for_record(Some(record), provider_id, &app.data_root);
        return prepare_official_target(app, &account_ref).await;
    }
    if record.get("virtual").is_some_and(Value::is_object) {
        return Err(CodexTranscribeError::new(
            400,
            "codex_transcribe_provider_unsupported",
            "暂不支持通过虚拟组合线路转写，请选择具体 Codex 线路",
        ));
    }
    let base_url = record_base_url(record);
    if base_url.is_empty() {
        return Err(CodexTranscribeError::new(
            400,
            "codex_transcribe_provider_base_url_missing",
            "该 Codex 线路未配置上游地址",
        ));
    }
    let token = extract_provider_token(record);
    if let Some(endpoint) = relay_voice_endpoint(&base_url) {
        if token.is_empty() {
            return Err(CodexTranscribeError::new(
                401,
                "codex_transcribe_credential_missing",
                "借道 Codex 线路缺少访问凭据，请重新导入分享码",
            ));
        }
        let client = build_http_client(app, &endpoint).await.map_err(|error| {
            CodexTranscribeError::new(
                502,
                "codex_transcribe_client_error",
                format!("创建 Codex 转写客户端失败: {error}"),
            )
        })?;
        return Ok(CodexTranscribeTarget::Relay {
            endpoint,
            auth_token: token,
            client,
        });
    }
    if !allow_shared_relay_upstream {
        return Err(CodexTranscribeError::new(
            400,
            "codex_transcribe_requires_chatgpt_oauth",
            "Codex 语音仅支持 ChatGPT 账号登录或官方共享线路，API Key / 自定义线路暂不支持，请切换账号或在语音设置中改用其他语音引擎",
        ));
    }
    let account_id = extract_provider_account_id(record);
    let candidates = direct_candidates(&base_url, &token, &account_id);
    let endpoint = candidates
        .first()
        .map(|candidate| candidate.endpoint.clone())
        .unwrap_or_else(|| base_url.clone());
    let client = build_http_client(app, &endpoint).await.map_err(|error| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_client_error",
            format!("创建 Codex 转写客户端失败: {error}"),
        )
    })?;
    Ok(CodexTranscribeTarget::Custom {
        candidates,
        client,
        provider_id: provider_id.to_owned(),
    })
}

async fn prepare_provider(
    app: &Arc<App>,
    provider_id: &str,
) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    let data_root = app.data_root.clone();
    let home = app.home_dir.clone();
    let pid = provider_id.to_owned();
    let record = tokio::task::spawn_blocking(move || lookup_codex_record(&data_root, &home, &pid))
        .await
        .unwrap_or(None);
    let Some(record) = record else {
        return Err(CodexTranscribeError::new(
            404,
            "codex_transcribe_provider_not_found",
            "Codex 线路不存在或已删除",
        ));
    };
    prepare_provider_record(app, &record, provider_id).await
}

pub async fn prepare(app: &Arc<App>) -> Result<CodexTranscribeTarget, CodexTranscribeError> {
    let settings = Arc::clone(&app.voice_native.settings);
    let data_root = app.data_root.clone();
    let selection =
        tokio::task::spawn_blocking(move || configured_selection(&settings, &data_root))
            .await
            .unwrap_or(CodexSelection::Official(String::new()));
    match selection {
        CodexSelection::Official(account_ref) => prepare_official_target(app, &account_ref).await,
        CodexSelection::Provider(provider_id) => prepare_provider(app, &provider_id).await,
    }
}

/// Transcribe audio bytes using an explicit host provider record. Used by the
/// borrowed-line voice relay; local voice turns go through [`prepare`].
pub async fn transcribe_provider_record(
    app: &Arc<App>,
    record: &Value,
    provider_id: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<String, CodexTranscribeError> {
    // This path is reached only after the host has validated an official
    // relay-share credential. The host may then use the shared line's own
    // upstream credential, while direct local selection remains OAuth/relay
    // only.
    let target = prepare_provider_record_mode(app, record, provider_id, true).await?;
    transcribe_target_audio(&target, mime, bytes).await
}

fn parse_transcript(status: u16, text: &str) -> Result<String, CodexTranscribeError> {
    let parsed = serde_json::from_str::<Value>(text).map_err(|_| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_invalid_response",
            "Codex 转写返回格式异常",
        )
    })?;
    let transcript = parsed.get("text").and_then(Value::as_str).ok_or_else(|| {
        CodexTranscribeError::new(
            502,
            "codex_transcribe_invalid_response",
            "Codex 转写返回缺少 text 字段",
        )
    })?;
    let _ = status;
    Ok(transcript.trim().to_owned())
}

async fn send_codex_backend(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    account_id: Option<&str>,
    mime: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<String, CodexTranscribeError> {
    let (content_type, body) = build_codex_multipart(mime, ext, bytes);
    let mut request = client
        .post(endpoint)
        .header("originator", "codex_cli_rs")
        .header("Accept", "application/json")
        .header("Content-Type", content_type);
    if !token.trim().is_empty() {
        request = request.header("Authorization", format!("Bearer {}", token.trim()));
    }
    if let Some(account_id) = account_id.map(str::trim).filter(|value| !value.is_empty()) {
        request = request.header("ChatGPT-Account-Id", account_id);
    }
    let response = request.body(body).send().await.map_err(|error| {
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
    parse_transcript(status.as_u16(), &text)
}

async fn send_openai_audio(
    client: &reqwest::Client,
    candidate: &DirectTranscribeCandidate,
    mime: &str,
    ext: &str,
    bytes: &[u8],
) -> Result<String, CodexTranscribeError> {
    let (content_type, body) = build_openai_multipart(mime, ext, &candidate.model, bytes);
    let mut request = client
        .post(&candidate.endpoint)
        .header("Accept", "application/json")
        .header("Content-Type", content_type);
    if !candidate.api_key.trim().is_empty() {
        request = request.header(
            "Authorization",
            format!("Bearer {}", candidate.api_key.trim()),
        );
    }
    let response = request.body(body).send().await.map_err(|error| {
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
    parse_transcript(status.as_u16(), &text)
}

async fn send_relay(
    client: &reqwest::Client,
    endpoint: &str,
    auth_token: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<String, CodexTranscribeError> {
    let response = client
        .post(endpoint)
        .header("Authorization", format!("Bearer {}", auth_token.trim()))
        .header("Accept", "application/json")
        .header("Content-Type", mime)
        .body(bytes.to_vec())
        .send()
        .await
        .map_err(|error| {
            CodexTranscribeError::new(
                502,
                "codex_transcribe_upstream_unreachable",
                format!("Codex 转写借道上游不可达: {error}"),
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
        return Err(relay_upstream_error(status.as_u16(), &text));
    }
    parse_transcript(status.as_u16(), &text)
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
    match target {
        CodexTranscribeTarget::Official {
            endpoint,
            auth,
            client,
        } => {
            send_codex_backend(
                client,
                endpoint,
                &auth.access_token,
                Some(&auth.account_id),
                mime,
                ext,
                bytes,
            )
            .await
        }
        CodexTranscribeTarget::Relay {
            endpoint,
            auth_token,
            client,
        } => send_relay(client, endpoint, auth_token, mime, bytes).await,
        CodexTranscribeTarget::Custom {
            candidates,
            client,
            provider_id: _,
        } => {
            let mut last_error = None;
            for (index, candidate) in candidates.iter().enumerate() {
                let result = match candidate.api {
                    DirectTranscribeApi::CodexBackend => {
                        let account_id = (!candidate.account_id.is_empty())
                            .then_some(candidate.account_id.as_str());
                        send_codex_backend(
                            client,
                            &candidate.endpoint,
                            &candidate.api_key,
                            account_id,
                            mime,
                            ext,
                            bytes,
                        )
                        .await
                    }
                    DirectTranscribeApi::OpenAiAudio => {
                        send_openai_audio(client, candidate, mime, ext, bytes).await
                    }
                };
                match result {
                    Ok(text) => return Ok(text),
                    Err(error)
                        if index + 1 < candidates.len()
                            && error.code == "codex_transcribe_not_implemented" =>
                    {
                        last_error = Some(error);
                    }
                    Err(error) => return Err(error),
                }
            }
            Err(last_error.unwrap_or_else(|| {
                CodexTranscribeError::new(
                    502,
                    "codex_transcribe_upstream_rejected",
                    "Codex 转写上游不可达",
                )
            }))
        }
    }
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

    fn test_client() -> reqwest::Client {
        reqwest::Client::builder().no_proxy().build().unwrap()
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
        assert_eq!(configured_account_ref(&settings, &dir), "0123456789abcdef");

        // Explicit setting wins over selection.
        let mut updates = serde_json::Map::new();
        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("fedcba9876543210".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        assert_eq!(configured_account_ref(&settings, &dir), "fedcba9876543210");

        // "global" maps to the CLI auth file (empty ref).
        updates.insert(SETTING_KEY.to_string(), Value::String("global".to_string()));
        settings.apply_settings(&updates).unwrap();
        assert_eq!(configured_account_ref(&settings, &dir), "");

        // Any Codex provider id is persisted as provider:<id>.
        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("provider:relay-line-1".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        assert_eq!(
            configured_account_ref(&settings, &dir),
            "provider:relay-line-1"
        );
        assert_eq!(
            configured_selection(&settings, &dir),
            CodexSelection::Provider("relay-line-1".to_string())
        );

        // Invalid values fall back to selection, never become a path.
        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("../evil".to_string()),
        );
        let _ = settings.apply_settings(&updates);
        assert_eq!(configured_account_ref(&settings, &dir), "0123456789abcdef");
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
    fn openai_multipart_carries_model_and_file() {
        let (content_type, body) =
            build_openai_multipart("audio/wav", "wav", "gpt-4o-mini-transcribe", b"AB");
        assert_eq!(
            content_type,
            format!("multipart/form-data; boundary={OPENAI_MULTIPART_BOUNDARY}")
        );
        let raw = String::from_utf8_lossy(&body);
        assert!(raw.contains("name=\"model\"\r\n\r\ngpt-4o-mini-transcribe\r\n"));
        assert!(raw.contains("name=\"file\"; filename=\"audio.wav\""));
        assert!(raw.contains("Content-Type: audio/wav\r\n\r\nAB"));
    }

    #[test]
    fn direct_candidates_cover_backend_and_openai_shapes() {
        let backend = direct_candidates("https://mirror.example/backend-api/codex", "k", "");
        assert_eq!(
            backend[0].endpoint,
            "https://mirror.example/backend-api/transcribe"
        );
        assert!(matches!(backend[0].api, DirectTranscribeApi::CodexBackend));

        let openai = direct_candidates("https://api.example/v1", "k", "acct");
        assert_eq!(
            openai[0].endpoint,
            "https://api.example/v1/audio/transcriptions"
        );
        assert!(matches!(openai[0].api, DirectTranscribeApi::OpenAiAudio));
        assert_eq!(openai[0].model, DEFAULT_MODEL);
        assert_eq!(openai[1].endpoint, "https://api.example/v1/transcribe");
        assert!(matches!(openai[1].api, DirectTranscribeApi::CodexBackend));
    }

    #[test]
    fn borrowed_codex_line_uses_host_voice_relay_endpoint() {
        assert_eq!(
            relay_voice_endpoint("https://host.example/codex-proxy/abc-1"),
            Some("https://host.example/codex-proxy/abc-1/voice/transcribe".to_string())
        );
        assert_eq!(
            relay_voice_endpoint("http://127.0.0.1:3000/codex-proxy/abc"),
            None
        );
        assert_eq!(relay_voice_endpoint("https://api.openai.com/v1"), None);
    }

    #[test]
    fn provider_status_recognizes_custom_and_borrowed_lines() {
        let dir = unique_temp_dir("provider-status");
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "custom-line",
                    "appType": "codex",
                    "name": "Custom",
                    "settingsConfig": {
                        "auth": {"OPENAI_API_KEY": "sk-test"},
                        "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://api.example/v1\"\n"
                    }
                },
                {
                    "id": "borrowed-line",
                    "appType": "codex",
                    "name": "Borrowed",
                    "settingsConfig": {
                        "auth": {"OPENAI_API_KEY": "mcr1.share.secret"},
                        "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://host.example/codex-proxy/abc-1\"\n"
                    }
                },
                {
                    "id": "borrowed-no-token",
                    "appType": "codex",
                    "name": "Borrowed without token",
                    "settingsConfig": {
                        "auth": {},
                        "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://host.example/codex-proxy/abc-2\"\n"
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();
        let mut updates = serde_json::Map::new();
        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("provider:custom-line".to_string()),
        );
        let settings = VoiceSettingsStore::new(&dir, &dir, &home);
        settings.apply_settings(&updates).unwrap();
        let custom = status(&settings, &dir, &home);
        assert_eq!(custom["ready"], false);
        assert_eq!(custom["kind"], "provider");
        assert_eq!(custom["reason"], "provider_requires_chatgpt_oauth");

        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("provider:borrowed-line".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        let borrowed = status(&settings, &dir, &home);
        assert_eq!(borrowed["ready"], true);
        assert_eq!(borrowed["kind"], "relay");

        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("provider:borrowed-no-token".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        let no_token = status(&settings, &dir, &home);
        assert_eq!(no_token["ready"], false);
        assert_eq!(no_token["reason"], "provider_credential_missing");

        updates.insert(
            SETTING_KEY.to_string(),
            Value::String("provider:missing-line".to_string()),
        );
        settings.apply_settings(&updates).unwrap();
        assert_eq!(
            status(&settings, &dir, &home)["reason"],
            "provider_not_found"
        );
    }

    #[test]
    fn mime_normalization_and_magic_detection() {
        assert_eq!(
            canonical_audio_mime("audio/webm;codecs=opus"),
            Some(("audio/webm", "webm"))
        );
        assert_eq!(
            canonical_audio_mime("audio/x-m4a"),
            Some(("audio/mp4", "m4a"))
        );
        assert_eq!(canonical_audio_mime("text/plain"), None);
        assert_eq!(
            detect_audio_mime(b"RIFF\0\0\0\0WAVEfmt "),
            Some("audio/wav")
        );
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

    fn test_official_target(endpoint: String) -> CodexTranscribeTarget {
        CodexTranscribeTarget::Official {
            endpoint,
            auth: CodexTranscribeAuth {
                access_token: "test-token".to_string(),
                account_id: "test-account".to_string(),
                account_ref: String::new(),
            },
            client: test_client(),
        }
    }

    #[tokio::test]
    async fn transcribe_posts_multipart_with_codex_auth_headers() {
        let (endpoint, server) = mock_http_once("200 OK", r#"{"text":"  hello codex  "}"#).await;
        let target = test_official_target(endpoint);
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
        let target = test_official_target(endpoint);
        let error = transcribe_target_audio(&target, "audio/wav", b"RIFFDATA")
            .await
            .unwrap_err();
        assert_eq!(error.code, "codex_transcribe_not_implemented");
        assert!(error.message.contains("HTTP 404"));
        let _ = server.await;
    }

    #[tokio::test]
    async fn relay_target_posts_raw_audio_with_share_credential() {
        let (endpoint, server) = mock_http_once("200 OK", r#"{"text":"from host"}"#).await;
        let target = CodexTranscribeTarget::Relay {
            endpoint: endpoint.replace("/transcribe", "/voice/transcribe"),
            auth_token: "mcr1.share.secret".to_string(),
            client: test_client(),
        };
        let text = transcribe_target_audio(&target, "audio/wav", b"RIFFDATA")
            .await
            .unwrap();
        assert_eq!(text, "from host");
        let raw = server.await.unwrap();
        let text_raw = String::from_utf8_lossy(&raw).to_string();
        assert!(text_raw.starts_with("POST /voice/transcribe HTTP/1.1\r\n"));
        let lower = text_raw.to_ascii_lowercase();
        assert!(lower.contains("authorization: bearer mcr1.share.secret"));
        assert!(lower.contains("content-type: audio/wav"));
        assert!(text_raw.ends_with("RIFFDATA"));
    }
}
