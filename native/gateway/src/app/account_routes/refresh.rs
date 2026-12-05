use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use multicc_core::{
    account_subscription as paths, claude_account_refresh as slots, codex_home_fs,
    official_accounts::{self as accounts, Vendor},
    provider_credentials, provider_store,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::{watch, Mutex as AsyncMutex, OwnedMutexGuard},
    task::JoinHandle,
};
use url::Url;

use super::{blocking, oauth, App};

const MINUTE: i64 = 60_000;

#[derive(Default)]
// watch channels keyed by vendor+id keep the pending-fanout shape explicit
#[allow(clippy::type_complexity)]
pub(crate) struct RefreshState {
    rows: Mutex<HashMap<(Vendor, String), Value>>,
    credential_writes: Mutex<HashMap<(Vendor, String), Weak<AsyncMutex<()>>>>,
    pending: Mutex<HashMap<(Vendor, String), watch::Receiver<Option<Value>>>>,
    profile: AsyncMutex<Option<(String, i64, Value)>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub(super) fn enabled(vendor: Vendor) -> bool {
    match vendor {
        Vendor::Codex => true,
        Vendor::Claude => !matches!(
            std::env::var("CLAUDE_OAUTH_AUTO_REFRESH").ok().as_deref(),
            Some("0" | "false" | "off" | "no")
        ),
    }
}

/// A vendor refresh can run a CLI for minutes. Only its own credential slot
/// is serialized against relogin and deletion during that time.
pub(super) async fn credential_write(app: &App, vendor: Vendor, id: &str) -> OwnedMutexGuard<()> {
    let lock = {
        let mut locks = app
            .account_subscription
            .refresh
            .credential_writes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        let key = (vendor, id.to_owned());
        match locks.get(&key).and_then(Weak::upgrade) {
            Some(lock) => lock,
            None => {
                let lock = Arc::new(AsyncMutex::new(()));
                locks.insert(key, Arc::downgrade(&lock));
                lock
            }
        }
    };
    lock.lock_owned().await
}

pub(super) fn status(app: &App, vendor: Vendor, id: &str) -> Value {
    app.account_subscription
        .refresh
        .rows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(vendor, id.to_owned()))
        .cloned()
        .unwrap_or(Value::Null)
}

pub(super) fn forget(app: &App, vendor: Vendor, id: &str) {
    app.account_subscription
        .refresh
        .rows
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(vendor, id.to_owned()));
}

pub(crate) async fn read_global_claude(home: &Path) -> Value {
    read_cli(
        &paths::cli_credentials_file(home),
        "Claude Code-credentials",
    )
    .await
}

async fn read_cli(file: &Path, service: &str) -> Value {
    let document = json!({
        "platform":if cfg!(target_os="macos") { "darwin" } else { std::env::consts::OS },
        "file":file,"service":service,
    });
    multicc_cpr::provider_host::read_cli(&document.to_string())
        .await
        .unwrap_or(Value::Null)
}

pub(super) async fn claude_get(
    app: &App,
    endpoint: &str,
    token: &str,
    usage: bool,
) -> Result<Value, Option<u16>> {
    let url = Url::parse(endpoint).map_err(|_| None)?;
    let mut request = crate::outbound::Request::get(url, Duration::from_secs(15));
    request.max_body = Some(1024 * 1024);
    request.headers = vec![
        ("authorization".into(), format!("Bearer {token}")),
        ("accept".into(), "application/json, text/plain, */*".into()),
        ("user-agent".into(), "axios/1.15.2".into()),
        ("cache-control".into(), "no-cache".into()),
    ];
    if usage {
        request
            .headers
            .push(("anthropic-beta".into(), "oauth-2025-04-20".into()));
    }
    let response = app.outbound.send(request).await.map_err(|_| None)?;
    if !(200..300).contains(&response.status) {
        return Err(Some(response.status));
    }
    serde_json::from_slice(&response.body).map_err(|_| None)
}

pub(super) async fn claude_profile(app: &App, credential: &Value) -> Value {
    let Some(token) = credential["accessToken"].as_str() else {
        return Value::Null;
    };
    let fingerprint = multicc_core::cli_login_identity::profile_cache_key(&token.into());
    let mut cache = app.account_subscription.refresh.profile.lock().await;
    let at = now();
    if let Some((key, updated, profile)) = cache.as_ref() {
        if key == &fingerprint && at.saturating_sub(*updated) < MINUTE * 2 {
            return profile.clone();
        }
    }
    let profile = claude_get(
        app,
        "https://api.anthropic.com/api/oauth/profile",
        token,
        false,
    )
    .await
    .unwrap_or(Value::Null);
    *cache = Some((fingerprint, now(), profile.clone()));
    profile
}

/// Start only for the standalone owner, after the application is initialized.
pub(super) fn start(app: &Arc<App>) -> JoinHandle<()> {
    let app = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::join!(refresh_loop(&app), codex_usage_loop(&app));
    })
}

async fn refresh_loop(app: &Weak<App>) {
    let mut timer = tokio::time::interval(Duration::from_secs(120));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        timer.tick().await;
        let Some(app) = app.upgrade() else {
            break;
        };
        clean_claude_orphans(&app).await;
        for vendor in [Vendor::Claude, Vendor::Codex] {
            let root = paths::official_root(&app.home_dir);
            let ids = blocking(move || Ok(vendor.ids(&root)))
                .await
                .unwrap_or_default();
            if enabled(vendor) {
                check(&app, vendor, "", false).await;
            }
            for id in ids {
                check(&app, vendor, &id, false).await;
            }
        }
    }
}

async fn clean_claude_orphans(app: &App) {
    let root = paths::official_root(&app.home_dir);
    let Ok(mut entries) = tokio::fs::read_dir(root.join("claude")).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(slots::orphan_id) else {
            continue;
        };
        if !entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let _lock = credential_write(app, Vendor::Claude, id).await;
        let file = paths::claude_account_file(&app.home_dir, id);
        if !matches!(tokio::fs::symlink_metadata(file).await, Err(err) if err.kind() == std::io::ErrorKind::NotFound)
        {
            continue;
        }
        if clear_isolated_claude(&app.home_dir, id).await.is_ok() {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

async fn codex_usage_loop(app: &Weak<App>) {
    let mut timer = tokio::time::interval(Duration::from_secs(600));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut blocked = HashMap::<String, i64>::new();
    loop {
        timer.tick().await;
        let Some(app) = app.upgrade() else {
            break;
        };
        let home = app.home_dir.clone();
        let ids = blocking(move || {
            let root = paths::official_root(&home);
            Ok(Vendor::Codex
                .ids(&root)
                .into_iter()
                .filter(|id| Vendor::Codex.describe(&root, id, now() as f64)["loggedIn"] == true)
                .collect::<Vec<_>>())
        })
        .await
        .unwrap_or_default();
        if ids.len() < 2 {
            continue;
        }
        blocked.retain(|_, until| *until > now());
        for id in ids {
            if blocked.contains_key(&id) {
                continue;
            }
            let mut result = codex_usage(&app, &id).await;
            if matches!(result, Err(Some(401 | 403)))
                && check(&app, Vendor::Codex, &id, true).await["outcome"] == "refreshed"
            {
                result = codex_usage(&app, &id).await;
            }
            match result {
                Ok(usage) => {
                    let root = app.data_root.clone();
                    let fetched = now() as f64;
                    let _ = blocking(move || {
                        let limits = multicc_core::usage_limit_poll::codex(&multicc_core::js::from_serde(&usage), fetched);
                        let value = multicc_core::js::to_serde(&limits);
                        let rows = value["windows"].as_array().into_iter().flatten().filter_map(|window| {
                            let (time, label) = match window["window"].as_str()? {
                                "1wk" => ("7d", "Weekly"),
                                "5h" => ("5h", "Current session"),
                                other => (other, "Monthly"),
                            };
                            let used = window["usedPercent"].as_f64()?;
                            Some(json!({"window":time,"label":label,"usedPercent":used.clamp(0.0,100.0),
                                "resetMs":window["resetMs"]}))
                        }).collect();
                        super::official::record_windows(&root, Vendor::Codex, &id, rows, fetched)
                    }).await;
                }
                Err(Some(status @ (401 | 403 | 429))) => {
                    let minutes = if status == 429 { 10 } else { 60 };
                    blocked.insert(id, now() + minutes * MINUTE);
                }
                Err(_) => {}
            }
        }
    }
}

async fn codex_usage(app: &App, id: &str) -> Result<Value, Option<u16>> {
    let auth = stored_auth(&paths::codex_auth_file(&app.home_dir, id)).await;
    let credential = provider_credentials::codex_auth(&auth);
    let Some(access) = credential["accessToken"].as_str() else {
        return Err(None);
    };
    let mut request = crate::outbound::Request::get(
        Url::parse(paths::CODEX_USAGE_URL).map_err(|_| None)?,
        Duration::from_secs(6),
    );
    request.max_body = Some(1024 * 1024);
    request.headers = vec![
        ("authorization".into(), format!("Bearer {access}")),
        ("accept".into(), "application/json".into()),
        ("originator".into(), paths::CODEX_USAGE_ORIGINATOR.into()),
    ];
    if let Some(account) = credential["accountId"].as_str().filter(|s| !s.is_empty()) {
        request
            .headers
            .push(("chatgpt-account-id".into(), account.into()));
    }
    let outbound = account_outbound(app, Vendor::Codex, id)
        .await
        .map_err(|_| None)?;
    let reply = outbound
        .as_ref()
        .unwrap_or(&app.outbound)
        .send(request)
        .await
        .map_err(|_| None)?;
    if !(200..300).contains(&reply.status) {
        return Err(Some(reply.status));
    }
    serde_json::from_slice(&reply.body).map_err(|_| None)
}

/// Explicit re-check is shared with the native proxy and quota recovery paths.
/// CLI-import copies are never refreshed by the app.
pub(super) async fn check(app: &Arc<App>, vendor: Vendor, id: &str, force: bool) -> Value {
    if !id.is_empty() && !accounts::valid_id(id) {
        return json!({"outcome":"invalid-account"});
    }
    if id.is_empty() && !enabled(vendor) {
        return json!({"outcome":"disabled"});
    }
    let key = (vendor, id.to_owned());
    let mut receiver = {
        let mut pending = app
            .account_subscription
            .refresh
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = pending.get(&key) {
            existing.clone()
        } else {
            let rows = app
                .account_subscription
                .refresh
                .rows
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(row) = rows
                .get(&key)
                .filter(|row| row["retryAfter"].as_i64().is_some_and(|t| t > now()))
            {
                return row["lastOutcome"].clone();
            }
            drop(rows);
            let (sender, receiver) = watch::channel(None);
            pending.insert(key.clone(), receiver.clone());
            tokio::spawn(run_check(Arc::clone(app), key, force, sender));
            receiver
        }
    };
    loop {
        if let Some(outcome) = receiver.borrow_and_update().clone() {
            return outcome;
        }
        if receiver.changed().await.is_err() {
            return json!({"outcome":"failed"});
        }
    }
}

struct PendingRefresh {
    app: Arc<App>,
    key: (Vendor, String),
}

impl Drop for PendingRefresh {
    fn drop(&mut self) {
        self.app
            .account_subscription
            .refresh
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

// The command may have rotated a single-use token by the time an HTTP client
// disconnects. Let the worker finish persisting and publishing its result.
async fn run_check(
    app: Arc<App>,
    key: (Vendor, String),
    force: bool,
    sender: watch::Sender<Option<Value>>,
) {
    let _pending = PendingRefresh {
        app: Arc::clone(&app),
        key: key.clone(),
    };
    let (vendor, target) = &key;
    let vendor = *vendor;
    let result = if vendor == Vendor::Claude {
        check_claude(&app, target, force).await
    } else {
        check_codex(&app, target, force).await
    };
    let at = now();
    let mut rows = app
        .account_subscription
        .refresh
        .rows
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let row = rows.entry(key).or_insert_with(|| json!({}));
    let earlier = row["consecutiveFailures"].as_i64().unwrap_or(0);
    let failures = if result == "failed" {
        earlier.saturating_add(1)
    } else {
        0
    };
    let previous_need = row["needsLogin"].clone();
    let terminal = matches!(result, "needs-login" | "no-credentials");
    let outcome = json!({"outcome":result,"at":at});
    *row = json!({
        "enabled":true,"inFlight":false,"lastCheckAt":at,"lastOutcome":outcome,
        "needsLogin":if terminal {
            if previous_need.is_null() { json!({"since":at}) } else { previous_need }
        } else { Value::Null },
        "consecutiveFailures":failures,
        "retryAfter":match result {
            "failed" => Some(at + (MINUTE * 2 * (1 << failures.min(5))).min(MINUTE * 60)),
            "needs-login" | "no-credentials" => Some(at + MINUTE * 10),
            "deferred" => Some(at + 90_000),
            _ => None,
        }
    });
    sender.send_replace(Some(outcome));
}

const AUTH_ENV_KEYS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "OPENAI_API_KEY",
    "OPENAI_BASE_URL",
    "OPENAI_ORG_ID",
    "OPENAI_PROJECT_ID",
    "CODEX_API_KEY",
];
const PROXY_KEYS: &[&str] = &[
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
];
const NO_PROXY_KEYS: &[&str] = &["no_proxy", "NO_PROXY"];

fn is_auth_override(key: &str) -> bool {
    AUTH_ENV_KEYS.contains(&key)
        || key.strip_prefix("OPENAI_").is_some_and(|suffix| {
            suffix
                .bytes()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
        })
}

fn command(bin: std::ffi::OsString, vendor: Vendor, isolated: Option<&Path>) -> Command {
    let mut cmd = Command::new(bin);
    cmd.current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for (key, _) in std::env::vars_os() {
        if key.to_str().is_some_and(is_auth_override) {
            cmd.env_remove(key);
        }
    }
    match vendor {
        Vendor::Claude => {
            cmd.env_remove("CLAUDECODE")
                .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR");
            if let Some(dir) = isolated {
                cmd.env("CLAUDE_CONFIG_DIR", dir);
            } else {
                cmd.env_remove("CLAUDE_CONFIG_DIR");
            }
        }
        Vendor::Codex => {
            if let Some(dir) = isolated {
                cmd.env("CODEX_HOME", dir);
            } else {
                cmd.env_remove("CODEX_HOME");
            }
        }
    }
    cmd
}

async fn egress_proxy(app: &App, vendor: Vendor, id: &str) -> Result<Option<String>, String> {
    let data = app.data_root.clone();
    let account = if id.is_empty() { "global" } else { id }.to_owned();
    let binding = blocking(move || accounts::egress_binding(&data, vendor, &account)).await?;
    match binding {
        Some(binding) => crate::egress_runtime::resolve_egress_proxy_url(&binding)
            .await
            .map(Some),
        None => Ok(None),
    }
}

pub(super) async fn account_outbound(
    app: &App,
    vendor: Vendor,
    id: &str,
) -> Result<Option<crate::outbound::Outbound>, String> {
    let proxy = egress_proxy(app, vendor, id).await?;
    Ok(proxy.map(|proxy| {
        let env = ["http_proxy", "https_proxy"]
            .into_iter()
            .map(|key| (key.to_owned(), proxy.clone()))
            .collect();
        crate::outbound::Outbound::new(crate::outbound::Options {
            env: Some(env),
            ..Default::default()
        })
    }))
}

async fn apply_egress(
    app: &App,
    vendor: Vendor,
    id: &str,
    command: &mut Command,
) -> Result<(), String> {
    if let Some(proxy) = egress_proxy(app, vendor, id).await? {
        for key in PROXY_KEYS {
            command.env(key, &proxy);
        }
        for key in NO_PROXY_KEYS {
            command.env(key, "localhost,127.0.0.1,::1");
        }
    }
    Ok(())
}

pub(super) async fn refresh_codex_models(app: &App, id: &str) {
    let root = paths::official_root(&app.home_dir);
    let Ok(home) = accounts::account_path(&root, id, "codexDir") else {
        return;
    };
    let Ok(proxy) = egress_proxy(app, Vendor::Codex, id).await else {
        return;
    };
    let mut env: HashMap<_, _> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(key, _)| !is_auth_override(key))
        .collect();
    if let Some(proxy) = proxy {
        for key in PROXY_KEYS {
            env.insert((*key).to_owned(), proxy.clone());
        }
        for key in NO_PROXY_KEYS {
            env.insert((*key).to_owned(), "localhost,127.0.0.1,::1".into());
        }
    }
    let _ = blocking(move || {
        multicc_core::codex_models::refresh(&json!({
        "home":home,"cliBin":crate::cli_bin::resolve_codex_bin_string(),"force":true,"env":env
    }).to_string())
    })
    .await;
}

async fn bounded_output(pipe: Option<impl AsyncRead + Unpin>) -> String {
    let mut data = Vec::new();
    if let Some(pipe) = pipe {
        let _ = pipe.take(1024 * 1024).read_to_end(&mut data).await;
    }
    String::from_utf8_lossy(&data).into_owned()
}

async fn invoke(cmd: &mut Command) -> Option<(String, String)> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    tokio::time::timeout(Duration::from_secs(120), async move {
        let (stdout, stderr, status) =
            tokio::join!(bounded_output(stdout), bounded_output(stderr), child.wait());
        status.ok().map(|_| (stdout, stderr))
    })
    .await
    .ok()
    .flatten()
}

async fn stored_auth(file: &Path) -> Value {
    let file = file.to_owned();
    blocking(move || accounts::credential(&file, "readJson", None, false, None))
        .await
        .unwrap_or(Value::Null)
}

async fn check_codex(app: &App, id: &str, force: bool) -> &'static str {
    let _guard = credential_write(app, Vendor::Codex, id).await;
    let file = paths::codex_auth_file(&app.home_dir, id);
    let auth = stored_auth(&file).await;
    if auth["auth_mode"].as_str().is_some_and(|s| s != "chatgpt") {
        return "not-oauth";
    }
    let token = |key| {
        auth["tokens"][key]
            .as_str()
            .filter(|v| !v.trim().is_empty())
    };
    let Some(access) = token("access_token") else {
        return "no-credentials";
    };
    if token("refresh_token").is_none() {
        return "no-credentials";
    }
    if !id.is_empty() {
        let root = paths::official_root(&app.home_dir);
        let desc = blocking({
            let id = id.to_owned();
            move || Ok(Vendor::Codex.describe(&root, &id, now() as f64))
        })
        .await
        .unwrap_or(Value::Null);
        if desc["cliCopy"] == true {
            return "cli_copy";
        }
    }
    let Some(exp) = provider_credentials::jwt(access)["exp"]
        .as_i64()
        .map(|t| t.saturating_mul(1000))
    else {
        return "no-expiry";
    };
    let remaining = exp.saturating_sub(now());
    if !force && remaining > 15 * MINUTE {
        return "fresh";
    }
    let mut cmd = command(
        crate::cli_bin::resolve_codex_bin(),
        Vendor::Codex,
        (!id.is_empty()).then(|| file.parent()).flatten(),
    );
    if apply_egress(app, Vendor::Codex, id, &mut cmd)
        .await
        .is_err()
    {
        return "failed";
    }
    cmd.args(["login", "status"]);
    let output = invoke(&mut cmd).await;
    let after = stored_auth(&file).await;
    if rotated_codex(access, &after) {
        return "refreshed";
    }
    if output.as_ref().is_some_and(|(stdout, stderr)| {
        [stdout, stderr]
            .iter()
            .any(|text| provider_credentials::codex_auth_dead(text, true))
    }) {
        return "needs-login";
    }
    if !force && remaining > 2 * MINUTE {
        return "deferred";
    }
    let mut cmd = command(
        crate::cli_bin::resolve_codex_bin(),
        Vendor::Codex,
        (!id.is_empty()).then(|| file.parent()).flatten(),
    );
    if apply_egress(app, Vendor::Codex, id, &mut cmd)
        .await
        .is_err()
    {
        return "failed";
    }
    cmd.args([
        "exec",
        "--json",
        "--skip-git-repo-check",
        "-c",
        r#"model_reasoning_effort="minimal""#,
        "回复ok",
    ]);
    let output = invoke(&mut cmd).await;
    if rotated_codex(access, &stored_auth(&file).await) {
        "refreshed"
    } else if output.as_ref().is_some_and(|(stdout, stderr)| {
        [stdout, stderr]
            .iter()
            .any(|text| provider_credentials::codex_auth_dead(text, false))
    }) {
        "needs-login"
    } else {
        "failed"
    }
}

fn rotated_codex(previous: &str, current: &Value) -> bool {
    current["tokens"]["access_token"]
        .as_str()
        .is_some_and(|token| !token.is_empty() && token != previous)
        && provider_credentials::codex_credential(current, now() as f64)["ok"] == true
}

struct ClaudeSlot {
    dir: PathBuf,
    service: String,
    user: String,
}

impl ClaudeSlot {
    fn new(dir: PathBuf) -> Self {
        let service = slots::service(&dir.to_string_lossy());
        let user = std::env::var("USER")
            .ok()
            .filter(|user| slots::valid_user(user))
            .unwrap_or_else(|| "claude-code-user".into());
        Self { dir, service, user }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(".credentials.json")
    }

    async fn read(&self) -> Value {
        if cfg!(target_os = "macos") {
            let mut cmd = self.security("find-generic-password");
            cmd.arg("-w").stdout(Stdio::piped());
            if let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await {
                if out.status.success() && out.stdout.len() <= 1024 * 1024 {
                    return provider_credentials::cli(&String::from_utf8_lossy(&out.stdout));
                }
            }
            return Value::Null;
        }
        read_cli(&self.file(), &self.service).await
    }

    fn security(&self, operation: &str) -> Command {
        let mut cmd = Command::new("/usr/bin/security");
        cmd.args([operation, "-a", &self.user, "-s", &self.service])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    async fn write(&self, data: &Value) -> Result<(), String> {
        if cfg!(target_os = "macos") {
            let hex = data
                .to_string()
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            let input = format!(
                "add-generic-password -U -a \"{}\" -s \"{}\" -X \"{}\"\n",
                self.user, self.service, hex
            );
            let mut child = Command::new("/usr/bin/security")
                .arg("-i")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| "cannot open isolated Keychain slot")?;
            let mut stdin = child.stdin.take().ok_or("cannot access security stdin")?;
            let status = tokio::time::timeout(Duration::from_secs(10), async move {
                stdin.write_all(input.as_bytes()).await?;
                drop(stdin);
                child.wait().await
            })
            .await
            .map_err(|_| "isolated Keychain write timed out")?
            .map_err(|_| "isolated Keychain write failed")?;
            if status.success()
                && self.read().await["accessToken"] == data["claudeAiOauth"]["accessToken"]
            {
                return Ok(());
            }
            return Err("isolated Keychain write failed".into());
        }
        let file = self.file();
        let data = data.clone();
        blocking(move || {
            let _lock = provider_store::lock(&file)?;
            provider_store::atomic_write(&file, &data)
        })
        .await
    }

    async fn clear(&self) {
        if cfg!(target_os = "macos") {
            let _ = tokio::time::timeout(
                Duration::from_secs(10),
                self.security("delete-generic-password").status(),
            )
            .await;
        } else {
            let _ = tokio::fs::remove_file(self.file()).await;
        }
    }
}

pub(super) async fn clear_isolated_claude(home: &Path, id: &str) -> Result<(), String> {
    let root = paths::official_root(home);
    let dir = accounts::account_path(&root, id, "claudeHomeDir").map_err(|e| e.message)?;
    let slot = ClaudeSlot::new(dir);
    slot.clear().await;
    if slot.read().await["ok"] == true {
        return Err("无法清理该 Claude 账号的旧凭据槽".into());
    }
    Ok(())
}

fn rotated_claude(before: &Value, after: &Value) -> bool {
    after["ok"] == true
        && before["accessToken"] != after["accessToken"]
        && after["expiresAt"]
            .as_f64()
            .is_some_and(|at| at > before["expiresAt"].as_f64().unwrap_or(0.0))
}

async fn adopt(file: PathBuf, cred: Value) -> Result<(), String> {
    let expires = cred["expiresAt"]
        .as_f64()
        .and_then(|t| chrono::DateTime::from_timestamp_millis(t as i64))
        .ok_or("invalid rotated credential expiry")?;
    let data = json!({
        "access_token":cred["accessToken"],"refresh_token":cred["refreshToken"],"expired":oauth::iso(expires),
        "last_refresh":oauth::iso(chrono::Utc::now()),"scopes":cred["scopes"],"subscription_type":cred["subscriptionType"],
    });
    blocking(move || accounts::credential(&file, "patchJson", Some(data), true, None).map(|_| ()))
        .await
}

fn claude_health_file(home: &Path, id: &str) -> PathBuf {
    let key = if id.is_empty() { "claude-cli" } else { id };
    paths::official_root(home)
        .join("refresh-health")
        .join(format!("{key}.json"))
}

async fn reserve_claude_probe(
    home: &Path,
    id: &str,
    expires: f64,
    refresh_expires: Value,
    force: bool,
) -> Result<bool, String> {
    let file = claude_health_file(home, id);
    blocking(move || {
        let _lock = provider_store::lock(&file)?;
        let mut state = provider_store::read(&file)?.unwrap_or_else(|| json!({}));
        if !state.is_object() { return Err("invalid Claude refresh health state".into()); }
        let at = now();
        let window = &state["probeWindow"];
        let spent = if window["expiresAt"].as_f64() == Some(expires) { window["probes"].as_u64().unwrap_or(0).min(u32::MAX as u64) as u32 } else { 0 };
        let park = &state["parked"];
        let parked = park.is_object() && park["credentialExpiresAt"].as_f64() == Some(expires);
        let plan = multicc_core::claude_refresh::decision(&json!({
            "now":at,"expiresAt":expires,"hasRefreshToken":true,
            "refreshExpiresAt":refresh_expires.as_f64(),"postExpiryAttemptedFor":state["postExpiryAttempt"]["credentialExpiresAt"],
            "parked":parked,"parkedFailureClass":if parked { &park["failureClass"] } else { &state["failureClass"] },
            "probes":spent,"maxProbes":2,"force":force
        }).to_string())?;
        if !plan.allow_probe { return Ok(false); }
        state["version"] = json!(1);
        state["updatedAt"] = json!(oauth::iso(chrono::Utc::now()));
        let probes = spent.max(plan.budget_floor).saturating_add(1);
        state["probeWindow"] = json!({"expiresAt":expires,"probes":probes});
        if plan.reserve_post_expiry {
            state["postExpiryAttempt"] = json!({"credentialExpiresAt":expires,"reservedAt":at});
        }
        provider_store::atomic_write(&file, &state)?;
        Ok(true)
    }).await
}

async fn check_claude(app: &App, id: &str, force: bool) -> &'static str {
    let _guard = credential_write(app, Vendor::Claude, id).await;
    let (before, isolated) = if id.is_empty() {
        (read_global_claude(&app.home_dir).await, None)
    } else {
        let root = paths::official_root(&app.home_dir);
        let Ok(file) = Vendor::Claude.file(&root, id) else {
            return "needs-login";
        };
        let raw = stored_auth(&file).await;
        if raw["source"] == "cli-import" {
            return "cli_copy";
        }
        let cred = provider_credentials::stored(&raw);
        let Ok(dir) = accounts::account_path(&root, id, "claudeHomeDir") else {
            return "needs-login";
        };
        (cred, Some((file, dir, raw)))
    };
    if before["ok"] != true || before["refreshToken"].as_str().unwrap_or("").is_empty() {
        return "needs-login";
    }
    let Some(exp) = before["expiresAt"].as_f64() else {
        return "no-expiry";
    };
    let remaining = (exp as i64).saturating_sub(now());
    if !force && remaining > 15 * MINUTE {
        return "fresh";
    }
    let slot = if let Some((file, dir, raw)) = &isolated {
        let slot = ClaudeSlot::new(dir.clone());
        let left = slot.read().await;
        if rotated_claude(&before, &left) {
            if adopt(file.clone(), left).await.is_err() {
                return "failed";
            }
            slot.clear().await;
            return "refreshed";
        }
        let create_dir = dir.clone();
        if blocking(move || {
            codex_home_fs::real_private_dir(
                &create_dir,
                "INVALID_CLAUDE_HOME",
                "invalid Claude account directory",
            )
            .map_err(|e| e.message)
        })
        .await
        .is_err()
        {
            return "failed";
        }
        let scopes = raw["scopes"]
            .as_array()
            .filter(|scopes| !scopes.is_empty())
            .cloned()
            .unwrap_or_else(|| {
                vec![
                    json!("user:profile"),
                    json!("user:inference"),
                    json!("user:sessions:claude_code"),
                    json!("user:mcp_servers"),
                    json!("user:file_upload"),
                ]
            });
        let value = json!({"claudeAiOauth":{
            "accessToken":before["accessToken"],"refreshToken":before["refreshToken"],
            "expiresAt":exp,"scopes":scopes,"subscriptionType":raw["subscription_type"],
        }});
        if slot.write(&value).await.is_err() {
            return "failed";
        }
        Some(slot)
    } else {
        None
    };
    let bin = crate::cli_bin::resolve_claude_bin();
    let dir = slot.as_ref().map(|slot| slot.dir.as_path());
    let mut cmd = command(bin.clone(), Vendor::Claude, dir);
    if apply_egress(app, Vendor::Claude, id, &mut cmd)
        .await
        .is_err()
    {
        return "failed";
    }
    cmd.args(["auth", "status", "--json"]);
    let mut output = invoke(&mut cmd).await;
    let read_after = async {
        match &slot {
            Some(slot) => slot.read().await,
            None => read_global_claude(&app.home_dir).await,
        }
    };
    let mut after = read_after.await;
    if !rotated_claude(&before, &after) && (force || remaining <= 5 * MINUTE) {
        if output.as_ref().is_some_and(|(stdout, stderr)| {
            [stdout, stderr]
                .iter()
                .any(|text| multicc_core::claude_refresh::looks_like_revoked_oauth(text))
        }) {
            return "needs-login";
        }
        let refresh_expires = isolated
            .as_ref()
            .map(|(_, _, raw)| raw["refreshTokenExpiresAt"].clone())
            .unwrap_or(Value::Null);
        match reserve_claude_probe(&app.home_dir, id, exp, refresh_expires, force).await {
            Ok(true) => {}
            Ok(false) => return "parked",
            Err(_) => return "failed",
        }
        let mut cmd = command(bin, Vendor::Claude, dir);
        if apply_egress(app, Vendor::Claude, id, &mut cmd)
            .await
            .is_err()
        {
            return "failed";
        }
        let model = std::env::var("CLAUDE_OAUTH_REFRESH_MODEL").unwrap_or_else(|_| "haiku".into());
        cmd.args([
            "-p",
            "ok",
            "--max-turns",
            "1",
            "--model",
            &model,
            "--strict-mcp-config",
            "--no-session-persistence",
        ]);
        output = invoke(&mut cmd).await;
        after = match &slot {
            Some(slot) => slot.read().await,
            None => read_global_claude(&app.home_dir).await,
        };
    }
    if !rotated_claude(&before, &after) {
        if output.as_ref().is_some_and(|(stdout, stderr)| {
            [stdout, stderr]
                .iter()
                .any(|text| multicc_core::claude_refresh::looks_like_revoked_oauth(text))
        }) {
            return "needs-login";
        }
        return if !force && remaining > 5 * MINUTE {
            "deferred"
        } else {
            "failed"
        };
    }
    if let (Some((file, _, _)), Some(slot)) = (isolated, slot) {
        if adopt(file, after).await.is_err() {
            return "failed";
        }
        slot.clear().await;
    }
    "refreshed"
}
