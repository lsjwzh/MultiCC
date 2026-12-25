//! "Sync to local terminal": write one provider's connection settings into the
//! user's own CLI config (`~/.claude/settings.json`, `~/.codex/config.toml`) so
//! a plain `claude` / `codex` started in a normal terminal uses that provider.
//!
//! This module owns the whole decision: which provider records are
//! syncable, how the local files are merged, backups, the match-back status
//! and the tiny state file that lets us undo a previous codex sync. The
//! gateway only resolves paths and turns the results into HTTP.
//!
//! Safety rules (see docs/gateway.md):
//! * every file we replace is copied to
//!   `<data_root>/local-cli-sync-backups/<timestamp>-<appType>/` first;
//! * writes are atomic and 0600;
//! * `~/.codex/auth.json` (the ChatGPT OAuth login) is never touched — the
//!   provider's API key is injected as `experimental_bearer_token` inside our
//!   own `[model_providers.multicc_sync]` table;
//! * OAuth account lines are rejected: their refresh tokens would invalidate
//!   each other when copied into the terminal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Map, Value};
use toml_edit::{DocumentMut, Item, Table};

use crate::js::serde::js_string;
use crate::state_file;

/// Routing keys the terminal's own login must not keep when a provider is
/// synced (or when going back to the built-in official provider).
pub const ROUTING_ENV_KEYS: [&str; 9] = [
    "ANTHROPIC_BASE_URL",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_MODEL",
    "ANTHROPIC_SMALL_FAST_MODEL",
    "ANTHROPIC_DEFAULT_OPUS_MODEL",
    "ANTHROPIC_DEFAULT_SONNET_MODEL",
    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
    "CLAUDE_CODE_SUBAGENT_MODEL",
];

/// The dedicated table name we write. A provider from cc-switch is usually
/// called `custom`; reusing that name would clobber an unrelated table the
/// user already has.
pub const CODEX_TABLE: &str = "multicc_sync";

const BACKUP_ROOT: &str = "local-cli-sync-backups";
const STATE_FILE: &str = "local-cli-sync-state.json";
const BACKUP_KEEP: usize = 20;

const OAUTH_MESSAGE: &str = "账号类线路的 OAuth 凭据不能复制到终端（刷新令牌会互相作废）";
const CLI_RELAY_MESSAGE: &str =
    "远程 CLI 模式由远端运行 CLI，不支持同步到本地终端配置（关闭远程 CLI 后可同步 HTTP 中转配置）";
const LOCAL_PROXY_PORT_MISSING: &str = "当前无法确定本机 MultiCC 代理端口，暂不支持本机代理同步";
pub const LOCAL_PROXY_TOKEN: &str = "multicc-local-proxy";
const VENDOR_PROVIDER_KEY: &str = "multicc_sync";

static SERIAL: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}

impl SyncError {
    pub fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn not_found() -> Self {
        Self::new(404, "PROVIDER_NOT_FOUND", "供应商不存在")
    }

    fn oauth() -> Self {
        Self::new(422, "PROVIDER_UNSUPPORTED", OAUTH_MESSAGE)
    }

    fn cli_relay() -> Self {
        Self::new(422, "PROVIDER_UNSUPPORTED", CLI_RELAY_MESSAGE)
    }

    fn io(what: &str, _error: &std::io::Error) -> Self {
        Self::new(500, "LOCAL_CLI_SYNC_FAILED", format!("{what}失败"))
    }
}

/// Where each supported local CLI stores its user-level config file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub claude: PathBuf,
    pub codex: PathBuf,
    pub codex_home: PathBuf,
    pub opencode: PathBuf,
    pub zcode_cli: PathBuf,
    pub zcode_v2: PathBuf,
    pub kimi_cred: PathBuf,
}

/// `CLAUDE_CONFIG_DIR` replaces `~/.claude` and `CODEX_HOME` replaces
/// `~/.codex`, exactly like the CLIs themselves. Empty values fall back.
pub fn paths(home: &Path, claude_config_dir: Option<&Path>, codex_home: Option<&Path>) -> Paths {
    paths_all(home, claude_config_dir, codex_home, None, None)
}

pub fn paths_all(
    home: &Path,
    claude_config_dir: Option<&Path>,
    codex_home: Option<&Path>,
    xdg_config_home: Option<&Path>,
    kimi_code_home: Option<&Path>,
) -> Paths {
    let claude_dir = claude_config_dir
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".claude"));
    let codex_home = codex_home
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".codex"));
    let config_home = xdg_config_home
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".config"));
    let kimi_home = kimi_code_home
        .filter(|path| !path.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| home.join(".kimi-code"));
    Paths {
        claude: claude_dir.join("settings.json"),
        codex: codex_home.join("config.toml"),
        codex_home,
        opencode: config_home.join("opencode").join("opencode.json"),
        zcode_cli: home.join(".zcode").join("cli").join("config.json"),
        zcode_v2: home.join(".zcode").join("v2").join("provider_config.json"),
        kimi_cred: kimi_home.join("credentials").join("manual.json"),
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

pub fn paths_from_env(home: &Path) -> Paths {
    let claude = env_path("CLAUDE_CONFIG_DIR");
    let codex = env_path("CODEX_HOME");
    let xdg = env_path("XDG_CONFIG_HOME");
    let kimi = env_path("KIMI_CODE_HOME");
    paths_all(
        home,
        claude.as_deref(),
        codex.as_deref(),
        xdg.as_deref(),
        kimi.as_deref(),
    )
}

/// `provider_store::records` is crate-private; callers outside the crate (the
/// gateway) get the same tolerant shape here. A corrupt/unreadable store means
/// "no match", never an error the page cannot render.
pub fn records_from_store(store: Option<&Value>) -> Vec<Value> {
    match store {
        None => vec![],
        Some(value) => value
            .as_array()
            .or_else(|| value.get("providers").and_then(Value::as_array))
            .cloned()
            .unwrap_or_default(),
    }
}

fn record_id(record: &Value) -> &str {
    record.get("id").and_then(Value::as_str).unwrap_or_default()
}

fn record_app_type(record: &Value) -> &str {
    record
        .get("appType")
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// `settingsConfig` is usually an object but cc-switch imports sometimes keep
/// it as a JSON string; both are accepted, anything unparsable is `{}`.
fn settings_config(record: &Value) -> Map<String, Value> {
    match record.get("settingsConfig") {
        Some(Value::String(text)) => match crate::json_lenient::from_str::<Value>(text) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        },
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    }
}

fn object_of(value: Option<&Value>) -> Map<String, Value> {
    value
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// String-valued `env` entries only: numbers/objects would not survive a plain
/// `KEY=value` environment and are not part of the CLI contract.
fn string_env(map: &Map<String, Value>) -> Map<String, Value> {
    let mut out = Map::new();
    for (key, value) in map {
        if let Some(text) = value.as_str() {
            out.insert(key.clone(), Value::String(text.to_string()));
        }
    }
    out
}

fn is_cli_relay(config: &Map<String, Value>) -> bool {
    config.get("cliRelay") == Some(&Value::Bool(true))
        || config.get("relayMode").and_then(Value::as_str) == Some("cli")
}

fn claude_env(record: &Value) -> Map<String, Value> {
    let config = settings_config(record);
    string_env(&object_of(config.get("env")))
}

fn env_text(env: &Map<String, Value>, key: &str) -> String {
    env.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn claude_credentials(env: &Map<String, Value>) -> (String, String) {
    let base = env_text(env, "ANTHROPIC_BASE_URL");
    let mut token = env_text(env, "ANTHROPIC_AUTH_TOKEN");
    if token.is_empty() {
        token = env_text(env, "ANTHROPIC_API_KEY");
    }
    (base, token)
}

fn normalized_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

fn sdk_base(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1")
    }
}

fn encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn decode_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Build the loopback MultiCC proxy URL for a provider so standalone OAuth
/// accounts and virtual pools can also serve a plain local terminal.
pub fn local_proxy_url(app_type: &str, provider_id: &str, port: u16) -> String {
    let encoded = encode_segment(provider_id);
    if app_type == "codex" {
        format!("http://127.0.0.1:{port}/codex-proxy/{encoded}")
    } else {
        format!("http://127.0.0.1:{port}/claude-proxy/{encoded}/remote")
    }
}

/// Parse a loopback MultiCC proxy URL back into `(app_type, provider_id)`.
/// Non-loopback URLs (remote relay shares) return `None`.
pub fn parse_local_proxy_url(raw: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return None;
    }
    let path = parsed.path().trim_end_matches('/');
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    match parts.as_slice() {
        [prefix, id, remote] | [prefix, id, remote, "v1"]
            if prefix.eq_ignore_ascii_case("claude-proxy")
                && remote.eq_ignore_ascii_case("remote")
                && !id.is_empty() =>
        {
            Some(("claude".to_string(), decode_segment(id)?))
        }
        [prefix, id] | [prefix, id, "v1"]
            if prefix.eq_ignore_ascii_case("codex-proxy") && !id.is_empty() =>
        {
            Some(("codex".to_string(), decode_segment(id)?))
        }
        _ => None,
    }
}

fn find_provider_record<'a>(
    records: &'a [Value],
    app_type: &str,
    provider_id: &str,
) -> Option<&'a Value> {
    records
        .iter()
        .find(|record| record_id(record) == provider_id && record_app_type(record) == app_type)
}

fn is_virtual_record(record: &Value) -> bool {
    record.get("virtual").is_some_and(Value::is_object)
}

fn provider_name_of(record: &Value, fallback: &str) -> String {
    record
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
        .to_string()
}

fn provider_models_of(record: &Value, app_type: &str) -> (String, Vec<String>) {
    let config = settings_config(record);
    let mut primary = record
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if primary.is_empty() {
        if app_type == "claude" {
            let env = string_env(&object_of(config.get("env")));
            primary = env_text(&env, "ANTHROPIC_MODEL");
        } else if let Some(toml) = config.get("config").and_then(Value::as_str) {
            if let Ok(doc) = toml.parse::<DocumentMut>() {
                primary = doc
                    .get("model")
                    .and_then(Item::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
            }
        }
    }
    let mut models = Vec::new();
    let mut push = |m: &str| {
        let m = m.trim();
        if !m.is_empty() && !models.iter().any(|existing: &String| existing == m) {
            models.push(m.to_string());
        }
    };
    push(&primary);
    for key in ["modelOptions", "models"] {
        if let Some(arr) = record.get(key).and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    push(s);
                }
            }
        }
    }
    if primary.is_empty() {
        if let Some(first) = models.first() {
            primary = first.clone();
        }
    }
    (primary, models)
}

struct ResolvedEndpoint {
    app_type: String,
    provider_id: String,
    name: String,
    base_url: String,
    api_key: String,
    model: String,
    models: Vec<String>,
    mode: &'static str,
}

fn resolve_endpoint(
    records: &[Value],
    app_type: &str,
    provider_id: &str,
    via_local_proxy: bool,
    local_proxy_port: Option<u16>,
) -> Result<ResolvedEndpoint, SyncError> {
    let record =
        find_provider_record(records, app_type, provider_id).ok_or_else(SyncError::not_found)?;
    let config = settings_config(record);
    if is_cli_relay(&config) {
        return Err(SyncError::cli_relay());
    }
    let name = provider_name_of(record, provider_id);
    let (model, models) = provider_models_of(record, app_type);
    if via_local_proxy {
        let port = local_proxy_port.filter(|&p| p > 0).ok_or_else(|| {
            SyncError::new(503, "LOCAL_PROXY_UNAVAILABLE", LOCAL_PROXY_PORT_MISSING)
        })?;
        return Ok(ResolvedEndpoint {
            app_type: app_type.to_string(),
            provider_id: provider_id.to_string(),
            name,
            base_url: local_proxy_url(app_type, provider_id, port),
            api_key: LOCAL_PROXY_TOKEN.to_string(),
            model,
            models,
            mode: "local_proxy",
        });
    }
    if is_virtual_record(record) {
        return Err(SyncError::new(
            422,
            "PROVIDER_UNSUPPORTED",
            "虚拟组合线路需要经 MultiCC 本机代理同步到终端",
        ));
    }
    if app_type == "claude" {
        let env = string_env(&object_of(config.get("env")));
        let (base, token) = claude_credentials(&env);
        if base.is_empty() && token.is_empty() {
            return Err(SyncError::oauth());
        }
        let base_url = if base.is_empty() {
            "https://api.anthropic.com".to_string()
        } else {
            base
        };
        Ok(ResolvedEndpoint {
            app_type: "claude".to_string(),
            provider_id: provider_id.to_string(),
            name,
            base_url,
            api_key: token,
            model,
            models,
            mode: "direct",
        })
    } else if app_type == "codex" {
        let toml = config
            .get("config")
            .filter(|value| value.is_string())
            .map(js_string)
            .unwrap_or_default();
        let auth = object_of(config.get("auth"));
        let api_key = auth
            .get("OPENAI_API_KEY")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        let base_url = toml
            .parse::<DocumentMut>()
            .ok()
            .and_then(|doc| provider_table(&doc))
            .and_then(|item| {
                item.as_table()
                    .and_then(|t| t.get("base_url"))
                    .and_then(Item::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default()
            .trim()
            .to_string();
        if base_url.is_empty() && api_key.is_empty() {
            return Err(SyncError::oauth());
        }
        let base_url = if base_url.is_empty() {
            "https://api.openai.com/v1".to_string()
        } else {
            base_url
        };
        Ok(ResolvedEndpoint {
            app_type: "codex".to_string(),
            provider_id: provider_id.to_string(),
            name,
            base_url,
            api_key,
            model,
            models,
            mode: "direct",
        })
    } else {
        Err(SyncError::not_found())
    }
}

fn claude_local_proxy_env(
    endpoint: &ResolvedEndpoint,
    record: Option<&Value>,
) -> Map<String, Value> {
    let mut additions = Map::new();
    additions.insert(
        "ANTHROPIC_BASE_URL".into(),
        Value::String(endpoint.base_url.clone()),
    );
    additions.insert(
        "ANTHROPIC_AUTH_TOKEN".into(),
        Value::String(endpoint.api_key.clone()),
    );
    if !endpoint.model.is_empty() {
        additions.insert(
            "ANTHROPIC_MODEL".into(),
            Value::String(endpoint.model.clone()),
        );
    }
    if let Some(rec) = record {
        let env = claude_env(rec);
        for key in [
            "ANTHROPIC_DEFAULT_OPUS_MODEL",
            "ANTHROPIC_DEFAULT_SONNET_MODEL",
            "ANTHROPIC_DEFAULT_HAIKU_MODEL",
            "ANTHROPIC_SMALL_FAST_MODEL",
        ] {
            let val = env_text(&env, key);
            if !val.is_empty() {
                additions.insert(key.into(), Value::String(val));
            }
        }
    }
    additions
}

fn codex_local_proxy_toml(endpoint: &ResolvedEndpoint) -> String {
    let mut doc = DocumentMut::new();
    if !endpoint.model.is_empty() {
        doc["model"] = toml_edit::value(endpoint.model.clone());
    }
    doc["model_provider"] = toml_edit::value(CODEX_TABLE);
    let mut providers = Table::new();
    providers.set_implicit(true);
    let mut table = Table::new();
    table["name"] = toml_edit::value(format!("MultiCC · {}", endpoint.name));
    table["base_url"] = toml_edit::value(endpoint.base_url.clone());
    table["wire_api"] = toml_edit::value("responses");
    table["requires_openai_auth"] = toml_edit::value(false);
    providers.insert(CODEX_TABLE, Item::Table(table));
    doc["model_providers"] = Item::Table(providers);
    doc.to_string()
}

fn credentials_match(
    (left_base, left_token): (&str, &str),
    (right_base, right_token): (&str, &str),
) -> bool {
    if normalized_url(left_base) != normalized_url(right_base) {
        return false;
    }
    // A provider without a credential matches on the URL alone; a provider
    // with one requires the local file to carry the exact same secret.
    right_token.is_empty() || left_token == right_token
}

enum ClaudeTarget {
    Official,
    Env(Map<String, Value>),
}

fn claude_target(records: &[Value], provider_id: &str) -> Result<ClaudeTarget, SyncError> {
    if provider_id == "claude-official" {
        return Ok(ClaudeTarget::Official);
    }
    let record = records
        .iter()
        .find(|record| record_id(record) == provider_id && record_app_type(record) == "claude")
        .ok_or_else(SyncError::not_found)?;
    let config = settings_config(record);
    if is_cli_relay(&config) {
        return Err(SyncError::cli_relay());
    }
    let env = string_env(&object_of(config.get("env")));
    let (base, token) = claude_credentials(&env);
    if base.is_empty() && token.is_empty() {
        return Err(SyncError::oauth());
    }
    let mut additions = Map::new();
    for (key, value) in env {
        if key.starts_with("MULTICC_") {
            continue;
        }
        if value.as_str().is_some_and(str::is_empty) {
            continue;
        }
        additions.insert(key, value);
    }
    Ok(ClaudeTarget::Env(additions))
}

fn parse_settings(text: &str) -> Result<Map<String, Value>, SyncError> {
    match crate::json_lenient::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(SyncError::new(
            409,
            "LOCAL_CONFIG_INVALID",
            "本地 Claude 配置不是有效的 JSON 对象，已停止同步（不会覆盖）",
        )),
    }
}

/// Strip the routing keys, then add the provider's own env. All other
/// top-level keys and non-routing env keys are preserved.
fn merge_claude_settings(
    existing: Option<&str>,
    target: &ClaudeTarget,
) -> Result<String, SyncError> {
    let mut root = match existing {
        Some(text) if !text.trim().is_empty() => parse_settings(text)?,
        _ => Map::new(),
    };
    let mut env = object_of(root.get("env"));
    for key in ROUTING_ENV_KEYS {
        env.remove(key);
    }
    if let ClaudeTarget::Env(additions) = target {
        for (key, value) in additions {
            env.insert(key.clone(), value.clone());
        }
    }
    if env.is_empty() {
        root.remove("env");
    } else {
        root.insert("env".into(), Value::Object(env));
    }
    let mut text = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成 Claude 配置失败"))?;
    text.push('\n');
    Ok(text)
}

enum CodexTarget {
    Official,
    Provider { toml: String, api_key: String },
}

fn codex_target(records: &[Value], provider_id: &str) -> Result<CodexTarget, SyncError> {
    if provider_id == "codex-official" {
        return Ok(CodexTarget::Official);
    }
    let record = records
        .iter()
        .find(|record| record_id(record) == provider_id && record_app_type(record) == "codex")
        .ok_or_else(SyncError::not_found)?;
    let config = settings_config(record);
    if is_cli_relay(&config) {
        return Err(SyncError::cli_relay());
    }
    let toml = config
        .get("config")
        .filter(|value| value.is_string())
        .map(js_string)
        .unwrap_or_default();
    let auth = object_of(config.get("auth"));
    let api_key = auth
        .get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let has_route = {
        match toml.parse::<DocumentMut>() {
            Ok(doc) => provider_table(&doc).is_some(),
            Err(_) => !toml.trim().is_empty(),
        }
    };
    if !has_route && api_key.is_empty() {
        return Err(SyncError::oauth());
    }
    Ok(CodexTarget::Provider { toml, api_key })
}

/// The single `[model_providers.<name>]` table of a provider config.
fn provider_table(doc: &DocumentMut) -> Option<Item> {
    let providers = doc.get("model_providers")?.as_table()?;
    let mut found = None;
    for (_, item) in providers.iter() {
        if let Some(table) = item.as_table() {
            if !table.is_empty() {
                found = Some(item.clone());
                break;
            }
        }
    }
    found
}

fn parse_codex(text: &str) -> Result<DocumentMut, SyncError> {
    if text.trim().is_empty() {
        return Ok(DocumentMut::new());
    }
    text.parse::<DocumentMut>().map_err(|_| {
        SyncError::new(
            409,
            "LOCAL_CONFIG_INVALID",
            "本地 Codex 配置不是有效的 TOML，已停止同步（不会覆盖）",
        )
    })
}

fn codex_state_path(data_root: &Path) -> PathBuf {
    data_root.join(STATE_FILE)
}

fn read_state(data_root: &Path) -> Map<String, Value> {
    let text = match fs::read_to_string(codex_state_path(data_root)) {
        Ok(text) => text,
        Err(_) => return Map::new(),
    };
    match crate::json_lenient::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn write_state(data_root: &Path, state: &Map<String, Value>) -> Result<(), SyncError> {
    let text = serde_json::to_string_pretty(&Value::Object(state.clone()))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成同步状态失败"))?;
    state_file::write_text_atomic(
        &codex_state_path(data_root),
        &format!("{text}\n"),
        state_file::FILE_MODE,
        state_file::DIR_MODE,
    )
    .map_err(|error| SyncError::io("写入同步状态", &error))
}

/// The value a top-level key had before our sync, so official restore can put
/// it back.
fn previous_entry(doc: &DocumentMut, key: &str) -> Value {
    match doc.get(key) {
        Some(item) if !item.is_none() => {
            json!({ "present": true, "value": item.to_string().trim() })
        }
        _ => json!({ "present": false }),
    }
}

/// What we wrote for a top-level key; restore only touches a key that still
/// holds exactly this value, so later user edits survive.
fn applied_entry(doc: &DocumentMut, key: &str) -> Value {
    match doc.get(key) {
        Some(item) if !item.is_none() => Value::String(item.to_string().trim().to_string()),
        _ => Value::Null,
    }
}

/// Undo the top-level keys our previous sync wrote, unless the user edited
/// them since (comparing against what we last applied).
fn restore_previous(doc: &mut DocumentMut, entry: &Map<String, Value>) {
    let applied = object_of(entry.get("applied"));
    let previous = object_of(entry.get("previous"));
    for (key, applied_value) in &applied {
        let current = doc.get(key);
        let current_text = current
            .filter(|item| !item.is_none())
            .map(|item| item.to_string().trim().to_string());
        let matches = match (applied_value, current_text) {
            (Value::Null, None) => true,
            (Value::String(expected), Some(actual)) => expected == &actual,
            _ => false,
        };
        if !matches {
            continue;
        }
        match previous.get(key) {
            Some(Value::Object(entry)) if entry.get("present") == Some(&Value::Bool(true)) => {
                let text = entry
                    .get("value")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if let Ok(value) = text.trim().parse::<toml_edit::Value>() {
                    doc[key.as_str()] = Item::Value(value);
                }
            }
            _ => {
                doc.as_table_mut().remove(key);
            }
        }
    }
}

fn remove_our_table(doc: &mut DocumentMut) {
    if let Some(providers) = doc.get_mut("model_providers").and_then(Item::as_table_mut) {
        providers.remove(CODEX_TABLE);
    }
}

fn provider_doc(text: &str) -> Result<DocumentMut, SyncError> {
    text.parse::<DocumentMut>().map_err(|_| {
        SyncError::new(
            422,
            "PROVIDER_UNSUPPORTED",
            "线路配置不是有效的 TOML，无法同步到终端",
        )
    })
}

fn apply_codex_provider(
    doc: &mut DocumentMut,
    provider_id: &str,
    provider_toml: &str,
    api_key: &str,
    codex_home: &Path,
    state: &mut Map<String, Value>,
) -> Result<(), SyncError> {
    let source = provider_doc(provider_toml)?;
    let table = provider_table(&source).ok_or_else(|| {
        SyncError::new(
            422,
            "PROVIDER_UNSUPPORTED",
            "线路配置没有 model_providers 表，无法同步到终端",
        )
    })?;

    // Copy every top-level scalar the provider sets, except the keys we own.
    let mut previous = Map::new();
    let mut applied = Map::new();
    let mut scalars = Vec::new();
    for (key, item) in source.iter() {
        if key == "model_providers" || !item.is_value() {
            continue;
        }
        if key == "model_provider" {
            continue;
        }
        if key == "model_catalog_json" {
            let catalog = item.as_str().unwrap_or_default();
            if catalog.is_empty() || !codex_home.join(catalog).is_file() {
                continue;
            }
        }
        scalars.push((key.to_string(), item.clone()));
    }
    for (key, item) in &scalars {
        previous.insert(key.clone(), previous_entry(doc, key));
        doc[key.as_str()] = item.clone();
    }
    for (key, _) in &scalars {
        applied.insert(key.clone(), applied_entry(doc, key));
    }
    // `model_provider` is owned by us: official restore removes it rather
    // than resurrecting whichever third-party name it had before.
    doc["model_provider"] = toml_edit::value(CODEX_TABLE);

    remove_our_table(doc);
    if doc.get("model_providers").is_none() {
        doc["model_providers"] = Item::Table(Table::new());
    }
    if let Some(providers) = doc.get_mut("model_providers").and_then(Item::as_table_mut) {
        providers.set_implicit(true);
    }
    let mut copied = table;
    if let Some(copied_table) = copied.as_table_mut() {
        copied_table.set_implicit(false);
        copied_table["requires_openai_auth"] = toml_edit::value(false);
        if api_key.is_empty() {
            copied_table.remove("experimental_bearer_token");
        } else {
            copied_table["experimental_bearer_token"] = toml_edit::value(api_key);
        }
    }
    if let Some(providers) = doc.get_mut("model_providers").and_then(Item::as_table_mut) {
        providers.insert(CODEX_TABLE, copied);
    }

    let mut entry = Map::new();
    entry.insert("providerId".into(), json!(provider_id));
    entry.insert("previous".into(), Value::Object(previous));
    entry.insert("applied".into(), Value::Object(applied));
    state.insert("codex".into(), Value::Object(entry));
    Ok(())
}

fn apply_codex_official(doc: &mut DocumentMut, state: &mut Map<String, Value>) {
    if let Some(Value::Object(entry)) = state.get("codex") {
        restore_previous(doc, entry);
    }
    if doc.get("model_provider").and_then(Item::as_str) == Some(CODEX_TABLE) {
        doc.as_table_mut().remove("model_provider");
    }
    remove_our_table(doc);
    state.remove("codex");
}

fn merge_codex_config(
    existing: Option<&str>,
    provider_id: &str,
    target: &CodexTarget,
    codex_home: &Path,
    data_root: &Path,
) -> Result<String, SyncError> {
    let mut doc = parse_codex(existing.unwrap_or_default())?;
    let original_state = read_state(data_root);
    let mut state = original_state.clone();
    // Always undo our previous sync first, so switching A -> B -> official
    // restores the user's own values exactly once.
    if let Some(Value::Object(entry)) = state.get("codex").cloned() {
        restore_previous(&mut doc, &entry);
    }
    match target {
        CodexTarget::Official => apply_codex_official(&mut doc, &mut state),
        CodexTarget::Provider { toml, api_key } => {
            apply_codex_provider(&mut doc, provider_id, toml, api_key, codex_home, &mut state)?
        }
    }
    if state != original_state {
        write_state(data_root, &state)?;
    }
    let mut text = doc.to_string();
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

// ── status ──────────────────────────────────────────────────────────────────

fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

fn claude_status(path: &Path, records: &[Value]) -> Value {
    let mut out = Map::new();
    out.insert("configPath".into(), json!(path.to_string_lossy()));
    let Some(text) = read_text(path) else {
        out.insert("providerId".into(), json!("claude-official"));
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let env = match crate::json_lenient::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => string_env(&object_of(map.get("env"))),
        _ => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
            return Value::Object(out);
        }
    };
    let (base, token) = claude_credentials(&env);
    if base.is_empty() && token.is_empty() {
        out.insert("providerId".into(), json!("claude-official"));
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    }
    if let Some((proxy_type, proxy_id)) = parse_local_proxy_url(&base) {
        if proxy_type == "claude" {
            out.insert("providerId".into(), json!(proxy_id));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!("local_proxy"));
            out.insert("baseUrl".into(), json!(base));
            return Value::Object(out);
        }
    }
    let local = (base.as_str(), token.as_str());
    let matched = records.iter().find_map(|record| {
        if record_app_type(record) != "claude" {
            return None;
        }
        if is_cli_relay(&settings_config(record)) {
            return None;
        }
        let provider_env = claude_env(record);
        let provider = claude_credentials(&provider_env);
        if provider.0.is_empty() && provider.1.is_empty() {
            return None;
        }
        credentials_match(local, (provider.0.as_str(), provider.1.as_str()))
            .then(|| record_id(record).to_string())
    });
    match matched {
        Some(id) => {
            out.insert("providerId".into(), json!(id));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!("direct"));
        }
        None => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
        }
    }
    if !base.is_empty() {
        out.insert("baseUrl".into(), json!(base));
    }
    Value::Object(out)
}

fn codex_status(path: &Path, records: &[Value]) -> Value {
    let mut out = Map::new();
    out.insert("configPath".into(), json!(path.to_string_lossy()));
    let Some(text) = read_text(path) else {
        out.insert("providerId".into(), json!("codex-official"));
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let doc = match parse_codex(&text) {
        Ok(doc) => doc,
        Err(_) => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
            return Value::Object(out);
        }
    };
    let name = doc
        .get("model_provider")
        .and_then(Item::as_str)
        .unwrap_or_default();
    if name.is_empty() || name == "openai" {
        out.insert("providerId".into(), json!("codex-official"));
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    }
    let table = doc
        .get("model_providers")
        .and_then(Item::as_table)
        .and_then(|providers| providers.get(name))
        .and_then(Item::as_table);
    let base = table
        .and_then(|table| table.get("base_url"))
        .and_then(Item::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let token = table
        .and_then(|table| table.get("experimental_bearer_token"))
        .and_then(Item::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if let Some((proxy_type, proxy_id)) = parse_local_proxy_url(&base) {
        if proxy_type == "codex" {
            out.insert("providerId".into(), json!(proxy_id));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!("local_proxy"));
            out.insert("baseUrl".into(), json!(base));
            return Value::Object(out);
        }
    }
    let matched = records.iter().find_map(|record| {
        if record_app_type(record) != "codex" {
            return None;
        }
        let target = codex_target(std::slice::from_ref(record), record_id(record)).ok()?;
        let CodexTarget::Provider { toml, api_key } = target else {
            return None;
        };
        let source = provider_doc(&toml).ok()?;
        let source_table = provider_table(&source)?;
        let source_table = source_table.as_table()?;
        let provider_base = source_table
            .get("base_url")
            .and_then(Item::as_str)
            .unwrap_or_default();
        if provider_base.is_empty()
            || !credentials_match(
                (base.as_str(), token.as_str()),
                (provider_base, api_key.as_str()),
            )
        {
            return None;
        }
        Some(record_id(record).to_string())
    });
    match matched {
        Some(id) => {
            out.insert("providerId".into(), json!(id));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!("direct"));
        }
        None => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
        }
    }
    if !base.is_empty() {
        out.insert("baseUrl".into(), json!(base));
    }
    Value::Object(out)
}

fn vendor_state_match(
    state_entry: Option<&Map<String, Value>>,
    base_url: &str,
    records: &[Value],
) -> Option<(String, String, &'static str)> {
    if let Some((proxy_type, proxy_id)) = parse_local_proxy_url(base_url) {
        return Some((proxy_id, proxy_type, "local_proxy"));
    }
    if let Some(entry) = state_entry {
        let saved_base = entry
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let saved_id = entry
            .get("providerId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let saved_type = entry
            .get("appType")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let saved_mode = if entry.get("mode").and_then(Value::as_str) == Some("local_proxy") {
            "local_proxy"
        } else {
            "direct"
        };
        if !saved_id.is_empty()
            && !saved_base.is_empty()
            && normalized_url(saved_base) == normalized_url(base_url)
        {
            return Some((saved_id.to_string(), saved_type.to_string(), saved_mode));
        }
    }
    let norm = normalized_url(base_url);
    if norm.is_empty() {
        return None;
    }
    for record in records {
        let app_type = record_app_type(record);
        if app_type == "claude" {
            let env = claude_env(record);
            let (base, _) = claude_credentials(&env);
            if !base.is_empty()
                && (normalized_url(&base) == norm || normalized_url(&sdk_base(&base)) == norm)
            {
                return Some((
                    record_id(record).to_string(),
                    "claude".to_string(),
                    "direct",
                ));
            }
        } else if app_type == "codex" {
            let cfg = settings_config(record);
            if let Some(toml) = cfg.get("config").and_then(Value::as_str) {
                if let Some(base) = toml
                    .parse::<DocumentMut>()
                    .ok()
                    .and_then(|doc| provider_table(&doc))
                    .and_then(|item| {
                        item.as_table()
                            .and_then(|t| t.get("base_url"))
                            .and_then(Item::as_str)
                            .map(str::to_string)
                    })
                {
                    if !base.is_empty() && normalized_url(&base) == norm {
                        return Some((
                            record_id(record).to_string(),
                            "codex".to_string(),
                            "direct",
                        ));
                    }
                }
            }
        }
    }
    None
}

fn opencode_status(path: &Path, records: &[Value], state: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("configPath".into(), json!(path.to_string_lossy()));
    let Some(text) = read_text(path) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let Ok(Value::Object(root)) = crate::json_lenient::from_str::<Value>(&text) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("unknown"));
        return Value::Object(out);
    };
    let synced = root
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|p| p.get(VENDOR_PROVIDER_KEY))
        .and_then(Value::as_object);
    let Some(synced) = synced else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let base = synced
        .get("options")
        .and_then(Value::as_object)
        .and_then(|o| o.get("baseURL"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let entry = state.get("opencode").and_then(Value::as_object);
    match vendor_state_match(entry, &base, records) {
        Some((id, app_type, mode)) => {
            out.insert("providerId".into(), json!(id));
            out.insert("providerAppType".into(), json!(app_type));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!(mode));
        }
        None => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
        }
    }
    if !base.is_empty() {
        out.insert("baseUrl".into(), json!(base));
    }
    Value::Object(out)
}

fn zcode_status(path: &Path, records: &[Value], state: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("configPath".into(), json!(path.to_string_lossy()));
    let Some(text) = read_text(path) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let Ok(Value::Object(root)) = crate::json_lenient::from_str::<Value>(&text) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("unknown"));
        return Value::Object(out);
    };
    let synced = root
        .get("provider")
        .and_then(Value::as_object)
        .and_then(|p| p.get(VENDOR_PROVIDER_KEY))
        .and_then(Value::as_object);
    let Some(synced) = synced else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let base = synced
        .get("options")
        .and_then(Value::as_object)
        .and_then(|o| o.get("baseURL"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let entry = state.get("zcode").and_then(Value::as_object);
    match vendor_state_match(entry, &base, records) {
        Some((id, app_type, mode)) => {
            out.insert("providerId".into(), json!(id));
            out.insert("providerAppType".into(), json!(app_type));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!(mode));
        }
        None => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
        }
    }
    if !base.is_empty() {
        out.insert("baseUrl".into(), json!(base));
    }
    Value::Object(out)
}

fn kimi_status(path: &Path, records: &[Value], state: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    out.insert("configPath".into(), json!(path.to_string_lossy()));
    let Some(text) = read_text(path) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("official"));
        return Value::Object(out);
    };
    let Ok(Value::Object(root)) = crate::json_lenient::from_str::<Value>(&text) else {
        out.insert("providerId".into(), Value::Null);
        out.insert("state".into(), json!("unknown"));
        return Value::Object(out);
    };
    let base = root
        .get("baseURL")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    let entry = state.get("kimi").and_then(Value::as_object);
    match vendor_state_match(entry, &base, records) {
        Some((id, app_type, mode)) => {
            out.insert("providerId".into(), json!(id));
            out.insert("providerAppType".into(), json!(app_type));
            out.insert("state".into(), json!("provider"));
            out.insert("mode".into(), json!(mode));
        }
        None => {
            out.insert("providerId".into(), Value::Null);
            out.insert("state".into(), json!("unknown"));
        }
    }
    if !base.is_empty() {
        out.insert("baseUrl".into(), json!(base));
    }
    Value::Object(out)
}

/// `GET /api/providers/local-cli`. Never returns credentials.
pub fn local_state(paths: &Paths, records: &[Value]) -> Value {
    let empty = Map::new();
    local_state_with_state(paths, records, &empty)
}

pub fn local_state_in(data_root: &Path, paths: &Paths, records: &[Value]) -> Value {
    let state = read_state(data_root);
    local_state_with_state(paths, records, &state)
}

fn local_state_with_state(paths: &Paths, records: &[Value], state: &Map<String, Value>) -> Value {
    json!({
        "claude": claude_status(&paths.claude, records),
        "codex": codex_status(&paths.codex, records),
        "opencode": opencode_status(&paths.opencode, records, state),
        "zcode": zcode_status(&paths.zcode_cli, records, state),
        "kimi": kimi_status(&paths.kimi_cred, records, state),
    })
}

// ── sync ────────────────────────────────────────────────────────────────────

pub struct SyncRequest<'a> {
    pub data_root: &'a Path,
    pub paths: &'a Paths,
    pub records: &'a [Value],
    pub app_type: &'a str,
    pub provider_id: &'a str,
    pub target_cli: Option<&'a str>,
    pub via_local_proxy: bool,
    pub reset: bool,
    pub local_proxy_port: Option<u16>,
}

#[derive(Debug)]
pub struct SyncReport {
    /// Target config files written or removed.
    pub files: Vec<PathBuf>,
    pub backup_dir: Option<PathBuf>,
    pub changed: bool,
    pub target_cli: String,
    pub mode: &'static str,
}

fn now_stamp() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%S%3fZ").to_string()
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

fn copy_private(source: &Path, target: &Path) -> std::io::Result<()> {
    let bytes = fs::read(source)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut handle = options.open(target)?;
    handle.write_all(&bytes)?;
    handle.sync_all()?;
    set_mode(target, 0o600)
}

/// Copy every existing file we are about to replace into a fresh 0700 backup
/// directory, then keep only the newest [`BACKUP_KEEP`] directories.
fn create_backup(
    data_root: &Path,
    app_type: &str,
    files: &[PathBuf],
) -> Result<PathBuf, SyncError> {
    let root = data_root.join(BACKUP_ROOT);
    fs::create_dir_all(&root).map_err(|error| SyncError::io("创建备份目录", &error))?;
    set_mode(&root, 0o700).map_err(|error| SyncError::io("设置备份目录权限", &error))?;
    let stamp = now_stamp();
    let mut candidate = root.join(format!("{stamp}-{app_type}"));
    let mut serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    while candidate.exists() {
        candidate = root.join(format!("{stamp}-{app_type}-{serial}"));
        serial += 1;
    }
    fs::create_dir(&candidate).map_err(|error| SyncError::io("创建备份目录", &error))?;
    set_mode(&candidate, 0o700).map_err(|error| SyncError::io("设置备份目录权限", &error))?;
    let mut manifest = Vec::new();
    for file in files {
        let existed = file.is_file();
        let name = file
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("file-{}", manifest.len()));
        if existed {
            copy_private(file, &candidate.join(&name))
                .map_err(|error| SyncError::io("备份本地配置", &error))?;
        }
        manifest
            .push(json!({ "path": file.to_string_lossy(), "existed": existed, "backup": name }));
    }
    let text = serde_json::to_string_pretty(&Value::Array(manifest))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成备份清单失败"))?;
    state_file::write_text_atomic(
        &candidate.join("manifest.json"),
        &format!("{text}\n"),
        0o600,
        0o700,
    )
    .map_err(|error| SyncError::io("写入备份清单", &error))?;
    prune_backups(&root);
    Ok(candidate)
}

fn prune_backups(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut names: Vec<std::ffi::OsString> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.file_name())
        .collect();
    names.sort();
    if names.len() <= BACKUP_KEEP {
        return;
    }
    let drop = names.len() - BACKUP_KEEP;
    for name in names.into_iter().take(drop) {
        let _ = fs::remove_dir_all(root.join(name));
    }
}

fn write_private(path: &Path, text: &str) -> Result<(), SyncError> {
    state_file::write_text_atomic(path, text, 0o600, 0o700)
        .map_err(|error| SyncError::io("写入本地配置", &error))
}

fn parse_json_object(text: &str, cli_label: &str) -> Result<Map<String, Value>, SyncError> {
    match crate::json_lenient::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(SyncError::new(
            409,
            "LOCAL_CONFIG_INVALID",
            format!("本地 {cli_label} 配置不是有效的 JSON 对象，已停止同步（不会覆盖）"),
        )),
    }
}

fn restore_json_model(root: &mut Map<String, Value>, entry: Option<&Map<String, Value>>) {
    let Some(entry) = entry else { return };
    let applied = entry.get("appliedModel").and_then(Value::as_str);
    let current = root.get("model").and_then(Value::as_str);
    if applied.is_some() && applied == current {
        match entry.get("previousModel").and_then(Value::as_str) {
            Some(prev) if !prev.is_empty() => {
                root.insert("model".into(), Value::String(prev.to_string()));
            }
            _ => {
                root.remove("model");
            }
        }
    }
}

fn sync_opencode(request: &SyncRequest<'_>) -> Result<SyncReport, SyncError> {
    let path = &request.paths.opencode;
    let existing = read_optional(path)?;
    let mut root = match existing.as_deref() {
        Some(text) if !text.trim().is_empty() => parse_json_object(text, "OpenCode")?,
        _ => Map::new(),
    };
    let original_state = read_state(request.data_root);
    let mut state = original_state.clone();
    let is_reset = request.reset
        || matches!(
            request.provider_id,
            "claude-official" | "codex-official" | "native"
        );
    let mode = if is_reset {
        let prev_entry = state.get("opencode").and_then(Value::as_object).cloned();
        restore_json_model(&mut root, prev_entry.as_ref());
        if let Some(providers) = root.get_mut("provider").and_then(Value::as_object_mut) {
            providers.remove(VENDOR_PROVIDER_KEY);
            if providers.is_empty() {
                root.remove("provider");
            }
        }
        if let Some(enabled) = root
            .get_mut("enabled_providers")
            .and_then(Value::as_array_mut)
        {
            enabled.retain(|v| v.as_str() != Some(VENDOR_PROVIDER_KEY));
            if enabled.is_empty() {
                root.remove("enabled_providers");
            }
        }
        state.remove("opencode");
        "official"
    } else {
        let ep = resolve_endpoint(
            request.records,
            request.app_type,
            request.provider_id,
            request.via_local_proxy,
            request.local_proxy_port,
        )?;
        let anthropic = ep.app_type == "claude";
        let base_url = if anthropic {
            sdk_base(&ep.base_url)
        } else {
            ep.base_url.clone()
        };
        let mut options = Map::new();
        options.insert("baseURL".into(), json!(base_url));
        if !ep.api_key.is_empty() {
            options.insert("apiKey".into(), json!(ep.api_key));
        }
        let mut models = Map::new();
        for m in &ep.models {
            models.insert(m.clone(), json!({ "name": m }));
        }
        let mut entry_obj = Map::new();
        entry_obj.insert(
            "npm".into(),
            json!(if anthropic {
                "@ai-sdk/anthropic"
            } else {
                "@ai-sdk/openai"
            }),
        );
        entry_obj.insert("name".into(), json!(ep.name));
        entry_obj.insert("options".into(), Value::Object(options));
        if !models.is_empty() {
            entry_obj.insert("models".into(), Value::Object(models));
        }
        let mut providers = object_of(root.get("provider"));
        providers.insert(VENDOR_PROVIDER_KEY.into(), Value::Object(entry_obj));
        root.insert("provider".into(), Value::Object(providers));
        if let Some(enabled) = root
            .get_mut("enabled_providers")
            .and_then(Value::as_array_mut)
        {
            if !enabled
                .iter()
                .any(|v| v.as_str() == Some(VENDOR_PROVIDER_KEY))
            {
                enabled.push(json!(VENDOR_PROVIDER_KEY));
            }
        }
        let prev_entry = state.get("opencode").and_then(Value::as_object).cloned();
        let prev_model = prev_entry
            .as_ref()
            .and_then(|e| e.get("previousModel").cloned())
            .unwrap_or_else(|| root.get("model").cloned().unwrap_or(Value::Null));
        let applied_model = if !ep.model.is_empty() {
            let qualified = format!("{VENDOR_PROVIDER_KEY}/{}", ep.model);
            root.insert("model".into(), json!(qualified));
            json!(qualified)
        } else {
            Value::Null
        };
        state.insert(
            "opencode".into(),
            json!({
                "providerId": ep.provider_id,
                "appType": ep.app_type,
                "mode": ep.mode,
                "baseUrl": base_url,
                "previousModel": prev_model,
                "appliedModel": applied_model,
            }),
        );
        ep.mode
    };
    let mut next = serde_json::to_string_pretty(&Value::Object(root))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成 OpenCode 配置失败"))?;
    next.push('\n');
    let changed = existing.as_deref() != Some(next.as_str());
    let files = vec![path.clone()];
    let backup_dir = if changed {
        let b = create_backup(request.data_root, "opencode", &files)?;
        write_private(path, &next)?;
        Some(b)
    } else {
        None
    };
    if state != original_state {
        write_state(request.data_root, &state)?;
    }
    Ok(SyncReport {
        files,
        backup_dir,
        changed,
        target_cli: "opencode".to_string(),
        mode,
    })
}

fn sync_zcode(request: &SyncRequest<'_>) -> Result<SyncReport, SyncError> {
    let cli_path = &request.paths.zcode_cli;
    let v2_path = &request.paths.zcode_v2;
    let cli_existing = read_optional(cli_path)?;
    let v2_existing = read_optional(v2_path)?;
    let mut cli_root = match cli_existing.as_deref() {
        Some(text) if !text.trim().is_empty() => parse_json_object(text, "ZCode")?,
        _ => Map::new(),
    };
    let mut v2_root = match v2_existing.as_deref() {
        Some(text) if !text.trim().is_empty() => parse_json_object(text, "ZCode v2")?,
        _ => Map::new(),
    };
    let original_state = read_state(request.data_root);
    let mut state = original_state.clone();
    let is_reset = request.reset
        || matches!(
            request.provider_id,
            "claude-official" | "codex-official" | "native"
        );
    let mode = if is_reset {
        let prev_entry = state.get("zcode").and_then(Value::as_object).cloned();
        restore_json_model(&mut cli_root, prev_entry.as_ref());
        if let Some(providers) = cli_root.get_mut("provider").and_then(Value::as_object_mut) {
            providers.remove(VENDOR_PROVIDER_KEY);
            if providers.is_empty() {
                cli_root.remove("provider");
            }
        }
        if let Some(rules) = v2_root
            .get_mut("config")
            .and_then(Value::as_object_mut)
            .and_then(|c| c.get_mut("providerConfigRules"))
            .and_then(Value::as_object_mut)
            .and_then(|p| p.get_mut("providerRules"))
            .and_then(Value::as_array_mut)
        {
            rules.retain(|r| {
                r.get("providerId").and_then(Value::as_str) != Some(VENDOR_PROVIDER_KEY)
            });
        }
        state.remove("zcode");
        "official"
    } else {
        let ep = resolve_endpoint(
            request.records,
            request.app_type,
            request.provider_id,
            request.via_local_proxy,
            request.local_proxy_port,
        )?;
        let anthropic = ep.app_type == "claude";
        let base_url = if anthropic {
            sdk_base(&ep.base_url)
        } else {
            ep.base_url.clone()
        };
        let mut opts = Map::new();
        opts.insert("baseURL".into(), json!(base_url));
        if !ep.api_key.is_empty() {
            opts.insert("apiKey".into(), json!(ep.api_key));
        }
        let mut defs = Map::new();
        for m in &ep.models {
            defs.insert(m.clone(), json!({ "id": m }));
        }
        let mut providers = object_of(cli_root.get("provider"));
        providers.insert(
            VENDOR_PROVIDER_KEY.into(),
            json!({
                "kind": if anthropic { "anthropic" } else { "openai" },
                "options": Value::Object(opts),
                "models": Value::Object(defs),
            }),
        );
        cli_root.insert("provider".into(), Value::Object(providers));
        let prev_entry = state.get("zcode").and_then(Value::as_object).cloned();
        let prev_model = prev_entry
            .as_ref()
            .and_then(|e| e.get("previousModel").cloned())
            .unwrap_or_else(|| cli_root.get("model").cloned().unwrap_or(Value::Null));
        let applied_model = if !ep.model.is_empty() {
            let qualified = format!("{VENDOR_PROVIDER_KEY}/{}", ep.model);
            cli_root.insert("model".into(), json!(qualified));
            json!(qualified)
        } else {
            Value::Null
        };

        // Merge into v2/provider_config.json without clobbering other rules.
        if !v2_root.contains_key("schemaVersion") {
            v2_root.insert("schemaVersion".into(), json!(1));
        }
        let mut v2_cfg = object_of(v2_root.get("config"));
        let mut pcr = object_of(v2_cfg.get("providerConfigRules"));
        let mut rules = pcr
            .get("providerRules")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        rules.retain(|r| r.get("providerId").and_then(Value::as_str) != Some(VENDOR_PROVIDER_KEY));
        let mut rule = json!({
            "providerId": VENDOR_PROVIDER_KEY,
            "providerName": ep.name,
            "enabled": true,
            "config": {
                "group": "standard-personal",
                "access": { "type": "api-key", "apiKey": ep.api_key },
                "api": { "type": if anthropic { "anthropic-messages" } else { "openai-responses" }, "baseUrl": base_url },
            }
        });
        if !ep.models.is_empty() {
            rule["config"]["personalModelIds"] = json!(ep.models);
        }
        rules.push(rule);
        pcr.insert("providerRules".into(), Value::Array(rules));
        v2_cfg.insert("providerConfigRules".into(), Value::Object(pcr));
        if !v2_cfg.contains_key("modelConfigRules") {
            v2_cfg.insert(
                "modelConfigRules".into(),
                json!({ "providerModelRules": [], "manualProviderModelRules": [] }),
            );
        }
        v2_root.insert("config".into(), Value::Object(v2_cfg));

        state.insert(
            "zcode".into(),
            json!({
                "providerId": ep.provider_id,
                "appType": ep.app_type,
                "mode": ep.mode,
                "baseUrl": base_url,
                "previousModel": prev_model,
                "appliedModel": applied_model,
            }),
        );
        ep.mode
    };
    let mut cli_next = serde_json::to_string_pretty(&Value::Object(cli_root))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成 ZCode 配置失败"))?;
    cli_next.push('\n');
    let mut v2_next = serde_json::to_string_pretty(&Value::Object(v2_root))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成 ZCode v2 配置失败"))?;
    v2_next.push('\n');
    let cli_changed = cli_existing.as_deref() != Some(cli_next.as_str());
    let v2_changed =
        (!is_reset || v2_existing.is_some()) && v2_existing.as_deref() != Some(v2_next.as_str());
    let changed = cli_changed || v2_changed;
    let mut files = vec![cli_path.clone()];
    if !is_reset || v2_existing.is_some() {
        files.push(v2_path.clone());
    }
    let backup_dir = if changed {
        let b = create_backup(request.data_root, "zcode", &files)?;
        if cli_changed {
            write_private(cli_path, &cli_next)?;
        }
        if v2_changed {
            write_private(v2_path, &v2_next)?;
        }
        Some(b)
    } else {
        None
    };
    if state != original_state {
        write_state(request.data_root, &state)?;
    }
    Ok(SyncReport {
        files,
        backup_dir,
        changed,
        target_cli: "zcode".to_string(),
        mode,
    })
}

fn sync_kimi(request: &SyncRequest<'_>) -> Result<SyncReport, SyncError> {
    let path = &request.paths.kimi_cred;
    let existing = read_optional(path)?;
    let original_state = read_state(request.data_root);
    let mut state = original_state.clone();
    let is_reset = request.reset
        || matches!(
            request.provider_id,
            "claude-official" | "codex-official" | "native"
        );
    let files = vec![path.clone()];
    if is_reset {
        state.remove("kimi");
        let changed = existing.is_some();
        let backup_dir = if changed {
            let b = create_backup(request.data_root, "kimi", &files)?;
            let _ = fs::remove_file(path);
            Some(b)
        } else {
            None
        };
        if state != original_state {
            write_state(request.data_root, &state)?;
        }
        return Ok(SyncReport {
            files,
            backup_dir,
            changed,
            target_cli: "kimi".to_string(),
            mode: "official",
        });
    }
    let ep = resolve_endpoint(
        request.records,
        request.app_type,
        request.provider_id,
        request.via_local_proxy,
        request.local_proxy_port,
    )?;
    if ep.api_key.is_empty() {
        return Err(SyncError::new(
            422,
            "PROVIDER_UNSUPPORTED",
            "该线路缺少 API Key，无法直接写入 Kimi Code（可改用本机代理模式）",
        ));
    }
    let mut payload = Map::new();
    payload.insert("apiKey".into(), json!(ep.api_key));
    if !ep.base_url.is_empty() {
        payload.insert("baseURL".into(), json!(ep.base_url));
    }
    let mut next = serde_json::to_string_pretty(&Value::Object(payload))
        .map_err(|_| SyncError::new(500, "LOCAL_CLI_SYNC_FAILED", "生成 Kimi 配置失败"))?;
    next.push('\n');
    state.insert(
        "kimi".into(),
        json!({
            "providerId": ep.provider_id,
            "appType": ep.app_type,
            "mode": ep.mode,
            "baseUrl": ep.base_url,
        }),
    );
    let changed = existing.as_deref() != Some(next.as_str());
    let backup_dir = if changed {
        let b = create_backup(request.data_root, "kimi", &files)?;
        write_private(path, &next)?;
        Some(b)
    } else {
        None
    };
    if state != original_state {
        write_state(request.data_root, &state)?;
    }
    Ok(SyncReport {
        files,
        backup_dir,
        changed,
        target_cli: "kimi".to_string(),
        mode: ep.mode,
    })
}

/// `POST /api/providers/:appType/:id/sync-local`.
pub fn sync(request: &SyncRequest<'_>) -> Result<SyncReport, SyncError> {
    let target_cli = request.target_cli.unwrap_or(request.app_type);
    match target_cli {
        "opencode" => return sync_opencode(request),
        "zcode" => return sync_zcode(request),
        "kimi" => return sync_kimi(request),
        "claude" if request.app_type != "claude" => {
            return Err(SyncError::new(
                422,
                "PROVIDER_UNSUPPORTED",
                "Claude 终端只支持 Anthropic 协议线路",
            ));
        }
        "codex" if request.app_type != "codex" => {
            return Err(SyncError::new(
                422,
                "PROVIDER_UNSUPPORTED",
                "Codex 终端只支持 OpenAI Responses 协议线路",
            ));
        }
        "claude" | "codex" => {}
        _ => return Err(SyncError::not_found()),
    }
    let paths = request.paths;
    let (path, next, mode) = match target_cli {
        "claude" => {
            let (target, mode) = if request.reset || request.provider_id == "claude-official" {
                (ClaudeTarget::Official, "official")
            } else if request.via_local_proxy {
                let ep = resolve_endpoint(
                    request.records,
                    "claude",
                    request.provider_id,
                    true,
                    request.local_proxy_port,
                )?;
                let rec = find_provider_record(request.records, "claude", request.provider_id);
                (
                    ClaudeTarget::Env(claude_local_proxy_env(&ep, rec)),
                    "local_proxy",
                )
            } else {
                (
                    claude_target(request.records, request.provider_id)?,
                    "direct",
                )
            };
            let existing = read_optional(&paths.claude)?;
            (
                paths.claude.clone(),
                merge_claude_settings(existing.as_deref(), &target)?,
                mode,
            )
        }
        "codex" => {
            let (target, mode) = if request.reset || request.provider_id == "codex-official" {
                (CodexTarget::Official, "official")
            } else if request.via_local_proxy {
                let ep = resolve_endpoint(
                    request.records,
                    "codex",
                    request.provider_id,
                    true,
                    request.local_proxy_port,
                )?;
                (
                    CodexTarget::Provider {
                        toml: codex_local_proxy_toml(&ep),
                        api_key: ep.api_key,
                    },
                    "local_proxy",
                )
            } else {
                (
                    codex_target(request.records, request.provider_id)?,
                    "direct",
                )
            };
            let existing = read_optional(&paths.codex)?;
            (
                paths.codex.clone(),
                merge_codex_config(
                    existing.as_deref(),
                    request.provider_id,
                    &target,
                    &paths.codex_home,
                    request.data_root,
                )?,
                mode,
            )
        }
        _ => return Err(SyncError::not_found()),
    };
    let changed = read_optional(&path)?.as_deref() != Some(next.as_str());
    let files = vec![path.clone()];
    if !changed {
        return Ok(SyncReport {
            files,
            backup_dir: None,
            changed: false,
            target_cli: target_cli.to_string(),
            mode,
        });
    }
    let backup_dir = create_backup(request.data_root, target_cli, &files)?;
    write_private(&path, &next)?;
    Ok(SyncReport {
        files,
        backup_dir: Some(backup_dir),
        changed: true,
        target_cli: target_cli.to_string(),
        mode,
    })
}

fn read_optional(path: &Path) -> Result<Option<String>, SyncError> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(SyncError::io("读取本地配置", &error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-local-cli-sync-{}-{tag}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn claude_record(id: &str, base: &str, token: &str) -> Value {
        json!({
            "id": id,
            "appType": "claude",
            "name": id,
            "settingsConfig": { "env": {
                "ANTHROPIC_BASE_URL": base,
                "ANTHROPIC_AUTH_TOKEN": token,
                "ANTHROPIC_MODEL": "claude-sonnet-5",
                "MULTICC_KEEP_OUT": "1",
                "EMPTY": ""
            }}
        })
    }

    fn codex_record(id: &str, base: &str, key: &str) -> Value {
        json!({
            "id": id,
            "appType": "codex",
            "name": id,
            "settingsConfig": {
                "auth": { "OPENAI_API_KEY": key },
                "config": format!(
                    "model_provider = \"custom\"\nmodel = \"deepseek-v4-pro\"\nmodel_catalog_json = \"cc-switch-model-catalog.json\"\n\n[model_providers.custom]\nname = \"DeepSeek\"\nbase_url = \"{base}\"\nwire_api = \"responses\"\nrequires_openai_auth = true\n"
                )
            }
        })
    }

    fn sync_at(request: &SyncRequest<'_>) -> Result<SyncReport, SyncError> {
        sync(request)
    }

    fn write_settings(home: &Path, text: &str) {
        let dir = home.join("claude-config");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("settings.json"), text).unwrap();
        let codex = home.join("codex-home");
        fs::create_dir_all(&codex).unwrap();
    }

    #[test]
    fn claude_merge_strips_routing_keeps_other_keys_and_skips_multicc() {
        let merged = merge_claude_settings(
            Some(
                r#"{"theme":"dark","env":{"ANTHROPIC_BASE_URL":"https://old","ANTHROPIC_MODEL":"old-model","ANTHROPIC_AUTH_TOKEN":"old","KEEP":"yes"},"permissions":{"allow":["Bash"]}}"#,
            ),
            &match claude_target(&[claude_record("p1", "https://new", "tok")], "p1").unwrap() {
                ClaudeTarget::Env(env) => ClaudeTarget::Env(env),
                ClaudeTarget::Official => panic!("expected a provider target"),
            },
        )
        .unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert_eq!(value["theme"], "dark");
        assert_eq!(value["permissions"]["allow"][0], "Bash");
        assert_eq!(value["env"]["KEEP"], "yes");
        assert_eq!(value["env"]["ANTHROPIC_BASE_URL"], "https://new");
        assert_eq!(value["env"]["ANTHROPIC_AUTH_TOKEN"], "tok");
        assert_eq!(value["env"]["ANTHROPIC_MODEL"], "claude-sonnet-5");
        assert!(value["env"].get("MULTICC_KEEP_OUT").is_none());
        assert!(value["env"].get("EMPTY").is_none());
    }

    #[test]
    fn claude_official_removes_the_whole_env_when_only_routing_was_left() {
        let merged = merge_claude_settings(
            Some(r#"{"env":{"ANTHROPIC_BASE_URL":"https://old","ANTHROPIC_MODEL":"m"}}"#),
            &ClaudeTarget::Official,
        )
        .unwrap();
        let value: Value = serde_json::from_str(&merged).unwrap();
        assert!(value.get("env").is_none());
        assert_eq!(value, json!({}));
    }

    #[test]
    fn claude_invalid_json_is_refused_and_file_untouched() {
        let merged = merge_claude_settings(Some("{not json"), &ClaudeTarget::Official);
        let error = merged.unwrap_err();
        assert_eq!(error.status, 409);
        assert_eq!(error.code, "LOCAL_CONFIG_INVALID");
    }

    #[test]
    fn oauth_account_lines_are_rejected_for_both_clis() {
        let claude = json!({"id":"acct","appType":"claude","settingsConfig":{"env":{"ANTHROPIC_MODEL":"m"}}});
        assert_eq!(claude_target(&[claude], "acct").err().unwrap().status, 422);
        let codex = json!({"id":"acct","appType":"codex","settingsConfig":{"auth":{},"config":""}});
        assert_eq!(codex_target(&[codex], "acct").err().unwrap().status, 422);
        assert_eq!(
            codex_target(&[], "missing").err().unwrap().code,
            "PROVIDER_NOT_FOUND"
        );
    }

    #[test]
    fn claude_api_key_only_provider_is_supported() {
        let record = json!({"id":"api","appType":"claude","settingsConfig":{"env":{"ANTHROPIC_API_KEY":"sk-ant"}}});
        match claude_target(&[record], "api").unwrap() {
            ClaudeTarget::Env(env) => assert_eq!(env["ANTHROPIC_API_KEY"], "sk-ant"),
            ClaudeTarget::Official => panic!("expected a provider target"),
        }
    }

    #[test]
    fn codex_sync_adds_our_table_and_restores_on_official() {
        let dir = temp("codex");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let home = dir.join("home");
        fs::create_dir_all(home.join("codex-home")).unwrap();
        fs::write(
            home.join("codex-home").join("config.toml"),
            "# keep me\nmodel = \"user-model\"\n\n[projects.\"/work\"]\ntrust_level = \"trusted\"\n\n[mcp_servers.x]\ncommand = \"npx\"\n",
        )
        .unwrap();
        fs::write(
            home.join("codex-home").join("auth.json"),
            r#"{"tokens":{"access_token":"oauth"}}"#,
        )
        .unwrap();
        fs::write(
            home.join("codex-home").join("cc-switch-model-catalog.json"),
            "[]",
        )
        .unwrap();
        let records = vec![codex_record("p1", "https://api.deepseek.com", "sk-key")];

        // `paths_from_env` reads the process environment; drive the test
        // through the merge helper with explicit paths instead.
        let existing = fs::read_to_string(home.join("codex-home").join("config.toml")).unwrap();
        let target = match codex_target(&records, "p1").unwrap() {
            CodexTarget::Provider { toml, api_key } => CodexTarget::Provider { toml, api_key },
            CodexTarget::Official => unreachable!(),
        };
        let text = merge_codex_config(
            Some(&existing),
            "p1",
            &target,
            &home.join("codex-home"),
            &data,
        )
        .unwrap();
        fs::write(home.join("codex-home").join("config.toml"), &text).unwrap();
        assert!(text.contains("# keep me"));
        assert!(text.contains("[projects.\"/work\"]"));
        assert!(text.contains("[mcp_servers.x]"));
        assert!(text.contains("model_provider = \"multicc_sync\""));
        assert!(text.contains("model = \"deepseek-v4-pro\""));
        assert!(text.contains("[model_providers.multicc_sync]"));
        assert!(text.contains("requires_openai_auth = false"));
        assert!(text.contains("experimental_bearer_token = \"sk-key\""));
        assert!(text.contains("model_catalog_json = \"cc-switch-model-catalog.json\""));
        // auth.json is never part of the sync.
        assert_eq!(
            fs::read_to_string(home.join("codex-home").join("auth.json")).unwrap(),
            r#"{"tokens":{"access_token":"oauth"}}"#
        );

        let back = merge_codex_config(
            Some(&text),
            "codex-official",
            &CodexTarget::Official,
            &home.join("codex-home"),
            &data,
        )
        .unwrap();
        assert!(back.contains("# keep me"));
        assert!(back.contains("[projects.\"/work\"]"));
        assert!(!back.contains("[model_providers.multicc_sync]"));
        assert!(!back.contains("model_provider"));
        assert!(back.contains("model = \"user-model\""));
        assert!(!back.contains("model_catalog_json"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_missing_catalog_file_drops_the_key() {
        let dir = temp("catalog");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let home = dir.join("home");
        fs::create_dir_all(home.join("codex-home")).unwrap();
        let records = vec![codex_record("p1", "https://api.deepseek.com", "k")];
        let target = codex_target(&records, "p1").unwrap();
        let text = merge_codex_config(
            Some("model = \"mine\"\n"),
            "p1",
            &target,
            &home.join("codex-home"),
            &data,
        )
        .unwrap();
        assert!(!text.contains("model_catalog_json"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_invalid_toml_is_refused() {
        let target = CodexTarget::Official;
        let dir = temp("bad-toml");
        let error = merge_codex_config(Some("[not closed"), "codex-official", &target, &dir, &dir)
            .unwrap_err();
        assert_eq!(error.status, 409);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn backups_are_created_private_and_pruned_to_the_newest_twenty() {
        let dir = temp("backup");
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let file = dir.join("settings.json");
        fs::write(&file, "{}").unwrap();
        for index in 0..25 {
            let dir = create_backup(&data, "claude", std::slice::from_ref(&file)).unwrap();
            assert!(dir.join("settings.json").is_file());
            if index == 0 {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o700);
                    let mode = fs::metadata(dir.join("settings.json"))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777;
                    assert_eq!(mode, 0o600);
                }
            }
        }
        let kept = fs::read_dir(data.join(BACKUP_ROOT)).unwrap().count();
        assert_eq!(kept, BACKUP_KEEP);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn status_matches_by_url_and_credential_without_leaking_secrets() {
        let dir = temp("status");
        let home = dir.join("home");
        write_settings(
            &home,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://relay/","ANTHROPIC_AUTH_TOKEN":"tok"}}"#,
        );
        let records = vec![claude_record("p1", "https://relay", "tok")];
        let paths = paths(
            &home,
            Some(&home.join("claude-config")),
            Some(&home.join("codex-home")),
        );
        let state = claude_status(&paths.claude, &records);
        assert_eq!(state["state"], "provider");
        assert_eq!(state["providerId"], "p1");
        assert_eq!(state["baseUrl"], "https://relay/");
        assert!(!state.to_string().contains("tok"));

        // A different token must not match (and must not be printed).
        let records = vec![claude_record("p1", "https://relay", "other")];
        let state = claude_status(&paths.claude, &records);
        assert_eq!(state["state"], "unknown");
        assert!(state["providerId"].is_null());

        // No routing keys -> the terminal's own login.
        fs::write(
            home.join("claude-config").join("settings.json"),
            r#"{"env":{"FOO":"1"}}"#,
        )
        .unwrap();
        let state = claude_status(&paths.claude, &records);
        assert_eq!(state["state"], "official");
        assert_eq!(state["providerId"], "claude-official");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_writes_files_atomically_and_reports_them() {
        let dir = temp("sync");
        let data = dir.join("data");
        let home = dir.join("home");
        fs::create_dir_all(home.join("claude-config")).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(
            home.join("claude-config").join("settings.json"),
            r#"{"theme":"dark","env":{"KEEP":"1","ANTHROPIC_BASE_URL":"https://old"}}"#,
        )
        .unwrap();
        let records = vec![claude_record("p1", "https://relay", "tok")];
        let paths = paths(
            &home,
            Some(&home.join("claude-config")),
            Some(&home.join("codex-home")),
        );
        let request = SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "p1",
            target_cli: None,
            via_local_proxy: false,
            reset: false,
            local_proxy_port: None,
        };
        let report = sync_at(&request).unwrap();
        assert!(report.changed);
        assert_eq!(
            report.files,
            vec![home.join("claude-config").join("settings.json")]
        );
        let written = fs::read_to_string(&report.files[0]).unwrap();
        let value: Value = serde_json::from_str(&written).unwrap();
        assert_eq!(value["theme"], "dark");
        assert_eq!(value["env"]["KEEP"], "1");
        assert_eq!(value["env"]["ANTHROPIC_BASE_URL"], "https://relay");
        assert_eq!(value["env"]["ANTHROPIC_AUTH_TOKEN"], "tok");
        let backup = report.backup_dir.unwrap();
        assert!(backup.join("settings.json").is_file());
        assert!(backup.join("manifest.json").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sync_is_idempotent_and_skips_the_backup() {
        let dir = temp("idempotent");
        let data = dir.join("data");
        let home = dir.join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let records = vec![claude_record("p1", "https://relay", "tok")];
        let paths = paths(&home, Some(&home), Some(&home));
        let request = SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "p1",
            target_cli: None,
            via_local_proxy: false,
            reset: false,
            local_proxy_port: None,
        };
        assert!(sync_at(&request).unwrap().changed);
        let second = sync_at(&request).unwrap();
        assert!(!second.changed);
        assert!(second.backup_dir.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn paths_honour_the_cli_overrides() {
        let home = Path::new("/home/u");
        let overridden = paths(
            home,
            Some(Path::new("/cfg/claude")),
            Some(Path::new("/cfg/codex")),
        );
        assert_eq!(
            overridden.claude,
            PathBuf::from("/cfg/claude/settings.json")
        );
        assert_eq!(overridden.codex, PathBuf::from("/cfg/codex/config.toml"));
        let defaults = paths(home, None, None);
        assert_eq!(
            defaults.claude,
            PathBuf::from("/home/u/.claude/settings.json")
        );
        assert_eq!(defaults.codex, PathBuf::from("/home/u/.codex/config.toml"));
        assert_eq!(
            defaults.opencode,
            PathBuf::from("/home/u/.config/opencode/opencode.json")
        );
        assert_eq!(
            defaults.zcode_cli,
            PathBuf::from("/home/u/.zcode/cli/config.json")
        );
        assert_eq!(
            defaults.kimi_cred,
            PathBuf::from("/home/u/.kimi-code/credentials/manual.json")
        );
    }

    #[test]
    fn cli_relay_providers_cannot_sync_to_terminal_and_do_not_match_local_state() {
        let dir = temp("cli-relay");
        let data = dir.join("data");
        let home = dir.join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let mut claude = claude_record(
            "c-relay",
            "https://host.example/claude-proxy/x/remote",
            "mcr1.tok",
        );
        claude["settingsConfig"]["cliRelay"] = json!(true);
        let codex = json!({
            "id": "x-relay",
            "appType": "codex",
            "settingsConfig": {
                "cliRelay": true,
                "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"https://host.example/codex-proxy/x\"\n",
                "auth": { "OPENAI_API_KEY": "mcr1.tok" }
            }
        });
        let records = vec![claude, codex];
        let paths = paths(&home, Some(&home), Some(&home));
        let claude_err = sync_at(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "c-relay",
            target_cli: None,
            via_local_proxy: false,
            reset: false,
            local_proxy_port: None,
        })
        .unwrap_err();
        assert_eq!(claude_err.status, 422);
        assert_eq!(claude_err.code, "PROVIDER_UNSUPPORTED");

        let codex_err = sync_at(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "codex",
            provider_id: "x-relay",
            target_cli: None,
            via_local_proxy: false,
            reset: false,
            local_proxy_port: None,
        })
        .unwrap_err();
        assert_eq!(codex_err.status, 422);
        assert_eq!(codex_err.code, "PROVIDER_UNSUPPORTED");

        fs::write(
            &paths.claude,
            r#"{"env":{"ANTHROPIC_BASE_URL":"https://host.example/claude-proxy/x/remote","ANTHROPIC_AUTH_TOKEN":"mcr1.tok"}}"#,
        )
        .unwrap();
        let state = local_state(&paths, &records);
        assert_eq!(state["claude"]["state"], "unknown");
        assert!(state["claude"]["providerId"].is_null());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn local_proxy_sync_supports_oauth_accounts_and_virtual_pools() {
        let dir = temp("local-proxy");
        let data = dir.join("data");
        let home = dir.join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let oauth_claude = json!({
            "id": "claude-official-0123456789abcdef",
            "appType": "claude",
            "name": "Claude Work",
            "officialAccountId": "0123456789abcdef",
            "isOfficial": true,
            "model": "claude-opus-4-6"
        });
        let virtual_codex = json!({
            "id": "virtual-codex-pool",
            "appType": "codex",
            "name": "Team Codex Pool",
            "virtual": { "strategy": "expiry", "members": [{ "id": "codex-official" }] },
            "model": "gpt-5.4"
        });
        let records = vec![oauth_claude, virtual_codex];
        let paths = paths(&home, None, None);

        let claude_rep = sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "claude-official-0123456789abcdef",
            target_cli: Some("claude"),
            via_local_proxy: true,
            reset: false,
            local_proxy_port: Some(3789),
        })
        .unwrap();
        assert!(claude_rep.changed);
        assert_eq!(claude_rep.mode, "local_proxy");

        let codex_rep = sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "codex",
            provider_id: "virtual-codex-pool",
            target_cli: Some("codex"),
            via_local_proxy: true,
            reset: false,
            local_proxy_port: Some(3789),
        })
        .unwrap();
        assert!(codex_rep.changed);
        assert_eq!(codex_rep.mode, "local_proxy");

        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["claude"]["state"], "provider");
        assert_eq!(
            state["claude"]["providerId"],
            "claude-official-0123456789abcdef"
        );
        assert_eq!(state["claude"]["mode"], "local_proxy");
        assert_eq!(state["codex"]["state"], "provider");
        assert_eq!(state["codex"]["providerId"], "virtual-codex-pool");
        assert_eq!(state["codex"]["mode"], "local_proxy");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn opencode_zcode_and_kimi_sync_and_reset_cleanly() {
        let dir = temp("vendors");
        let data = dir.join("data");
        let home = dir.join("home");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&home).unwrap();
        let records = vec![
            claude_record("ds-claude", "https://api.deepseek.com/anthropic", "sk-ds"),
            codex_record("ds-codex", "https://api.deepseek.com/v1", "sk-ds-oai"),
        ];
        let paths = paths(&home, None, None);

        // OpenCode sync (preserves unrelated settings) -> state -> reset
        fs::create_dir_all(paths.opencode.parent().unwrap()).unwrap();
        fs::write(
            &paths.opencode,
            r#"{"theme":"light","model":"existing/model"}"#,
        )
        .unwrap();
        let oc = sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "ds-claude",
            target_cli: Some("opencode"),
            via_local_proxy: false,
            reset: false,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        assert!(oc.changed);
        let oc_doc: Value =
            serde_json::from_str(&fs::read_to_string(&paths.opencode).unwrap()).unwrap();
        assert_eq!(oc_doc["theme"], "light");
        assert_eq!(
            oc_doc["provider"]["multicc_sync"]["npm"],
            "@ai-sdk/anthropic"
        );
        assert_eq!(
            oc_doc["provider"]["multicc_sync"]["options"]["baseURL"],
            "https://api.deepseek.com/anthropic/v1"
        );
        assert_eq!(oc_doc["model"], "multicc_sync/claude-sonnet-5");

        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["opencode"]["state"], "provider");
        assert_eq!(state["opencode"]["providerId"], "ds-claude");
        assert_eq!(state["opencode"]["providerAppType"], "claude");

        sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "claude-official",
            target_cli: Some("opencode"),
            via_local_proxy: false,
            reset: true,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        let oc_after: Value =
            serde_json::from_str(&fs::read_to_string(&paths.opencode).unwrap()).unwrap();
        assert_eq!(oc_after["model"], "existing/model");
        assert!(oc_after.get("provider").is_none());

        // ZCode sync + reset
        let zc = sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "codex",
            provider_id: "ds-codex",
            target_cli: Some("zcode"),
            via_local_proxy: false,
            reset: false,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        assert!(zc.changed);
        assert!(paths.zcode_cli.is_file());
        assert!(paths.zcode_v2.is_file());
        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["zcode"]["state"], "provider");
        assert_eq!(state["zcode"]["providerId"], "ds-codex");

        sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "codex",
            provider_id: "codex-official",
            target_cli: Some("zcode"),
            via_local_proxy: false,
            reset: true,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["zcode"]["state"], "official");

        // Kimi Code sync + reset
        let km = sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "ds-claude",
            target_cli: Some("kimi"),
            via_local_proxy: false,
            reset: false,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        assert!(km.changed);
        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["kimi"]["state"], "provider");
        assert_eq!(state["kimi"]["providerId"], "ds-claude");

        sync(&SyncRequest {
            data_root: &data,
            paths: &paths,
            records: &records,
            app_type: "claude",
            provider_id: "claude-official",
            target_cli: Some("kimi"),
            via_local_proxy: false,
            reset: true,
            local_proxy_port: Some(3000),
        })
        .unwrap();
        assert!(!paths.kimi_cred.exists());
        let state = local_state_in(&data, &paths, &records);
        assert_eq!(state["kimi"]["state"], "official");
        fs::remove_dir_all(dir).unwrap();
    }
}
