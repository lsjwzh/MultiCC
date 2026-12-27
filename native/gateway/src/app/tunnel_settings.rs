//! The standalone gateway reads and patches the same tunnel-config.json as the
//! source installation. The public settings view never carries provider keys.
use super::{express, now_ms, App};
use axum::{body::Body, http::Response};
use multicc_core::{
    js::string::{js_trim, utf16_len},
    sakura_launcher, state_file,
};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::process::Command;

#[cfg(target_os = "macos")]
mod sakura_repair;
mod status;
pub(super) use status::read as read_status;

const PROVIDERS: [&str; 5] = ["phddns", "tailscale", "natapp", "cpolar", "sakurafrp"];
const DEFAULT_FAIL_THRESHOLD: u32 = 4;
const LIMITS: [(&str, u32, u32, u32); 4] = [
    ("intervalSec", 10, 2_147_483, 30),
    ("failThreshold", 1, 100, DEFAULT_FAIL_THRESHOLD),
    ("restartCooldownSec", 0, 86_400, 120),
    ("maxRestartsPerHour", 1, 100, 5),
];
const ONE_HOUR_MS: i64 = 3_600_000;

#[derive(Default, Clone)]
struct ProviderRuntime {
    healthy: Option<bool>,
    fail_streak: u32,
    probe_url: String,
    last_check_at: Option<i64>,
    last_http_code: Option<u16>,
    last_restart_at: Option<i64>,
    last_action: String,
    restart_times: Vec<i64>,
    probe_verdict: String,
    probe_error: String,
}

impl ProviderRuntime {
    fn record_probe(&mut self, url: &str, healthy: bool, threshold: u32) -> bool {
        if self.probe_url != url {
            self.probe_url = url.to_owned();
            self.fail_streak = 0;
        }
        if healthy {
            self.fail_streak = 0;
            return false;
        }
        self.fail_streak = self.fail_streak.saturating_add(1);
        self.fail_streak >= threshold
    }

    fn prune(&mut self, now: i64) {
        self.restart_times.retain(|&ts| now - ts < ONE_HOUR_MS);
    }

    fn to_json(&self, now: i64) -> Value {
        let restarts_last_hour = self
            .restart_times
            .iter()
            .filter(|&&ts| now - ts < ONE_HOUR_MS)
            .count();
        json!({
            "healthy": self.healthy,
            "failStreak": self.fail_streak,
            "lastCheckAt": self.last_check_at,
            "lastHttpCode": self.last_http_code.unwrap_or(0),
            "lastRestartAt": self.last_restart_at,
            "lastAction": self.last_action,
            "restartsLastHour": restarts_last_hour,
            "probeVerdict": self.probe_verdict,
            "probeError": self.probe_error,
        })
    }
}

#[derive(Default)]
struct MonitorState {
    running: bool,
    providers: HashMap<String, ProviderRuntime>,
}

fn monitor_registry() -> &'static Mutex<HashMap<PathBuf, MonitorState>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, MonitorState>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn with_monitor_state<R>(root: &Path, f: impl FnOnce(&mut MonitorState) -> R) -> R {
    let mut map = monitor_registry().lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.entry(root.to_path_buf()).or_default();
    f(entry)
}

fn snapshot_monitor_state(root: &Path) -> (bool, Value) {
    let now = now_ms();
    let map = monitor_registry().lock().unwrap_or_else(|e| e.into_inner());
    let Some(state) = map.get(root) else {
        return (false, json!({}));
    };
    let mut providers = Map::new();
    for (name, runtime) in &state.providers {
        providers.insert(name.clone(), runtime.to_json(now));
    }
    (state.running, Value::Object(providers))
}

fn default_command(provider: &str) -> Option<&'static str> {
    match provider {
        "natapp" => Some("natapp -authtoken={authtoken}"),
        "cpolar" => Some("cpolar http {port}"),
        "sakurafrp" => Some("frpc -f {authtoken}"),
        _ => None,
    }
}

fn display_name(provider: &str) -> &'static str {
    match provider {
        "phddns" => "花生壳 (PhDDNS)",
        "tailscale" => "Tailscale",
        "natapp" => "natapp",
        "cpolar" => "cpolar",
        "sakurafrp" => "樱花frp (Sakura)",
        _ => "tunnel",
    }
}

fn defaults() -> Value {
    let mut cfg = json!({});
    for name in PROVIDERS {
        let mut provider = json!({"enabled":false, "monitorOnly":false, "url":""});
        if let Some(cmd) = default_command(name) {
            provider["authtoken"] = json!("");
            provider["port"] = json!(3000);
            provider["startCmd"] = json!(cmd);
        } else if name == "tailscale" {
            provider["funnel"] = json!(false);
            provider["funnelPort"] = json!(3000);
        }
        cfg[name] = provider;
    }
    for (key, _, _, value) in LIMITS {
        cfg[key] = json!(value);
    }
    cfg
}

fn read_config(path: &Path) -> io::Result<Value> {
    let mut cfg = defaults();
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cfg),
        Err(e) => return Err(e),
    };
    let stored: serde_json::Map<String, Value> = serde_json::from_slice(&bytes)?;
    for (key, value) in stored {
        if PROVIDERS.contains(&key.as_str()) {
            let fields = value.as_object().ok_or(io::ErrorKind::InvalidData)?;
            cfg[&key].as_object_mut().unwrap().extend(fields.clone());
        } else {
            cfg[key] = value;
        }
    }
    Ok(cfg)
}

pub(super) async fn config(app: &App) -> io::Result<Value> {
    let path = app.data_root.join("tunnel-config.json");
    tokio::task::spawn_blocking(move || read_config(&path)).await?
}

pub(super) async fn public_enabled(app: &App) -> io::Result<bool> {
    let cfg = config(app).await?;
    Ok(cfg["tailscale"]["funnel"] == true
        || PROVIDERS.iter().any(|name| cfg[name]["enabled"] == true))
}

fn public_config(mut cfg: Value) -> Value {
    for name in ["sakurafrp", "natapp", "cpolar"] {
        let token = cfg[name].as_object_mut().unwrap().remove("authtoken");
        cfg[name]["hasAuthtoken"] = json!(token
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()));
    }
    cfg
}

fn number(value: &Value, key: &str, min: u32, max: u32) -> Result<Value, String> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0. && (f64::from(min)..=f64::from(max)).contains(n))
        .map(|n| json!(n as u32))
        .ok_or_else(|| format!("{key} must be an integer between {min} and {max}"))
}

fn valid_http_url(url: &str) -> bool {
    !url.contains(['\r', '\n', '\0'])
        && utf16_len(url) <= 2048
        && url::Url::parse(url)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

fn apply_patch(cfg: &mut Value, body: &Value) -> Result<(), String> {
    for (key, min, max, _) in LIMITS {
        if let Some(value) = body.get(key) {
            cfg[key] = number(value, key, min, max)?;
        }
    }
    for name in PROVIDERS {
        let Some(fields) = body[name].as_object() else {
            continue;
        };
        let provider = &mut cfg[name];
        for key in ["enabled", "monitorOnly"] {
            if let Some(value) = fields.get(key).and_then(Value::as_bool) {
                provider[key] = json!(value);
            }
        }
        if let Some(url) = fields.get("url").and_then(Value::as_str).map(js_trim) {
            if !url.is_empty() && !valid_http_url(url) {
                return Err(format!("{name}.url must be an http(s) URL"));
            }
            provider["url"] = json!(url);
        }
        if default_command(name).is_none() {
            continue;
        }
        for key in ["authtoken", "startCmd"] {
            if let Some(text) = fields.get(key).and_then(Value::as_str).map(js_trim) {
                if text.contains(['\r', '\n', '\0'])
                    || utf16_len(text) > 4096
                    || (key == "startCmd" && text.is_empty())
                {
                    return Err(format!("{name}.{key} is invalid"));
                }
                provider[key] = json!(text);
            }
        }
        if let Some(port) = fields.get("port") {
            provider["port"] = number(port, &format!("{name}.port"), 1, 65_535)?;
        }
    }
    Ok(())
}

pub(super) async fn save(
    app: &App,
    ctx: &express::RequestCtx,
    body: Value,
    write_guard: tokio::sync::OwnedMutexGuard<()>,
) -> Response<Body> {
    // This runs under host_ops_write, after any queued password change.
    let has_token = app
        .auth
        .with_local_runtime(|auth| !auth.secret.is_empty())
        .unwrap_or(false);
    if !has_token && PROVIDERS.iter().any(|name| body[name]["enabled"] == true) {
        return express::json(
            ctx,
            400,
            &json!({"error":"开启外网访问前必须先设置 ACCESS_TOKEN"}),
            &[],
        );
    }
    let path = app.data_root.join("tunnel-config.json");
    let saved = tokio::task::spawn_blocking(move || -> io::Result<Result<Value, String>> {
        // Keep the read-modify-write serialized even if the HTTP client disconnects.
        let _guard = write_guard;
        let mut cfg = read_config(&path)?;
        if let Err(error) = apply_patch(&mut cfg, &body) {
            return Ok(Err(error));
        }
        state_file::write_json_atomic(&path, &cfg)?;
        Ok(Ok(public_config(cfg)))
    })
    .await;
    match saved {
        Ok(Ok(Ok(cfg))) => express::json(ctx, 200, &json!({"ok":true, "config":cfg}), &[]),
        Ok(Ok(Err(error))) => express::json(ctx, 400, &json!({"error":error}), &[]),
        _ => express::error(ctx, 500, "cannot save tunnel settings"),
    }
}

fn find_binary(program: &str, extra: &[PathBuf]) -> Option<PathBuf> {
    let filename = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    extra
        .iter()
        .cloned()
        .chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(&filename)),
        )
        .chain(
            ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"]
                .map(|dir| Path::new(dir).join(&filename)),
        )
        .find(|p| crate::cli_bin::is_runnable_file(p))
}

fn sakura_launcher_app(home: &Path, start_cmd: Option<&str>) -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let trimmed = start_cmd.map(js_trim).unwrap_or("");
    if !trimmed.is_empty() && Some(trimmed) != default_command("sakurafrp") {
        return None;
    }
    [
        PathBuf::from("/Applications/SakuraLauncher.app"),
        home.join("Applications/SakuraLauncher.app"),
    ]
    .into_iter()
    .find(|p| p.is_dir())
}

fn frpc_extra_bin(app: &App) -> PathBuf {
    multicc_core::ssh_tunnel::state_dir(&app.data_root, &app.package_root, &app.home_dir)
        .join("bin")
        .join(format!("frpc{}", std::env::consts::EXE_SUFFIX))
}

pub(super) async fn settings(app: &App, ctx: &express::RequestCtx) -> Response<Body> {
    let path = app.data_root.join("tunnel-config.json");
    let frpc = frpc_extra_bin(app);
    let home = app.home_dir.clone();
    let data_root = app.data_root.clone();
    let status = tokio::task::spawn_blocking(move || -> io::Result<Value> {
        let cfg = read_config(&path)?;
        let launcher = sakura_launcher_app(&home, cfg["sakurafrp"]["startCmd"].as_str()).is_some();
        let availability = json!({
            "phddns": Path::new("/Applications/PhDDNS.app").is_dir(),
            "tailscale": status::tailscale_bin().is_some(),
            "natapp": find_binary("natapp", &[PathBuf::from("/opt/natapp/natapp")]).is_some(),
            "cpolar": find_binary("cpolar", &[]).is_some(),
            "sakurafrp": launcher || find_binary("frpc", &[frpc]).is_some(),
        });
        let (monitor_running, providers) = snapshot_monitor_state(&data_root);
        Ok(json!({
            "config": public_config(cfg),
            "availability": availability,
            "monitorRunning": monitor_running,
            "providers": providers,
        }))
    })
    .await;
    match status {
        Ok(Ok(value)) => express::json(ctx, 200, &value, &[("Cache-Control", "no-store")]),
        _ => express::error(ctx, 500, "cannot read tunnel settings"),
    }
}

fn redact_secret(text: &str, secret: &str) -> String {
    let mut out = if secret.is_empty() {
        text.to_owned()
    } else {
        text.replace(secret, "***")
    };
    if out.chars().count() > 300 {
        out = out.chars().take(300).collect::<String>();
        out.push('…');
    }
    out
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(any(windows, test))]
fn windows_cmd_quote(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn render_start_command(start_cmd: &str, token: &str, port: u64, windows: bool) -> String {
    let quoted_token = if windows {
        #[cfg(any(windows, test))]
        {
            windows_cmd_quote(token)
        }
        #[cfg(not(any(windows, test)))]
        {
            shell_quote(token)
        }
    } else {
        shell_quote(token)
    };
    start_cmd
        .replace("{authtoken}", &quoted_token)
        .replace("{port}", &port.to_string())
}

async fn run_bounded_output(
    program: &Path,
    args: &[&str],
    timeout_secs: u64,
) -> io::Result<std::process::Output> {
    let output = tokio::time::timeout(
        Duration::from_secs(timeout_secs),
        Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "command timed out"))??;
    Ok(output)
}

async fn run_tailscale_cmd(args: &[&str]) -> Result<String, (u16, String)> {
    let Some(program) = tokio::task::spawn_blocking(status::tailscale_bin)
        .await
        .ok()
        .flatten()
    else {
        return Err((400, "tailscale 未安装, 请先安装其客户端".to_owned()));
    };
    let output = run_bounded_output(&program, args, 15)
        .await
        .map_err(|e| (500, format!("tailscale 执行失败: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        return Err((
            400,
            if detail.is_empty() {
                "tailscale command failed".to_owned()
            } else {
                detail
            },
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

async fn restart_phddns() -> Result<String, (u16, String)> {
    let app_path = Path::new("/Applications/PhDDNS.app");
    if !cfg!(target_os = "macos") || !app_path.is_dir() {
        return Err((400, "phddns 未安装, 请先安装其客户端".to_owned()));
    }
    let _ = run_bounded_output(
        Path::new("/usr/bin/killall"),
        &["PhtunnelService", "PhDDNS"],
        10,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let out = run_bounded_output(
        Path::new("/usr/bin/open"),
        &["/Applications/PhDDNS.app"],
        15,
    )
    .await
    .map_err(|e| (500, format!("phddns start failed: {e}")))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err((
            400,
            if err.is_empty() {
                "phddns start failed".to_owned()
            } else {
                err
            },
        ));
    }
    Ok("已重启花生壳 (PhDDNS)".to_owned())
}

async fn restart_tailscale(cfg: &Value) -> Result<String, (u16, String)> {
    let funnel = cfg["tailscale"]["funnel"] == true;
    if funnel {
        let port = cfg["tailscale"]["funnelPort"]
            .as_u64()
            .filter(|p| (1..=65_535).contains(p))
            .unwrap_or(3000);
        let port_str = port.to_string();
        run_tailscale_cmd(&["funnel", "--bg", &port_str]).await?;
        Ok(format!(
            "已重新应用 Tailscale Funnel（端口 {port}），等待公网复检"
        ))
    } else {
        run_tailscale_cmd(&["up"]).await?;
        Ok("已执行 tailscale up".to_owned())
    }
}

async fn restart_cli_provider(
    app: &App,
    provider: &str,
    cfg: &Value,
) -> Result<String, (u16, String)> {
    let pc = &cfg[provider];
    let token = pc["authtoken"].as_str().unwrap_or("");
    let port = pc["port"]
        .as_u64()
        .filter(|p| (1..=65_535).contains(p))
        .unwrap_or(3000);
    let start_cmd = pc["startCmd"]
        .as_str()
        .map(js_trim)
        .filter(|s| !s.is_empty())
        .or_else(|| default_command(provider))
        .ok_or_else(|| (400, format!("{provider} 缺少启动命令")))?;

    let extra: Vec<PathBuf> = match provider {
        "natapp" => vec![PathBuf::from("/opt/natapp/natapp")],
        "sakurafrp" => vec![frpc_extra_bin(app)],
        _ => Vec::new(),
    };
    let bin_name = if provider == "sakurafrp" {
        "frpc".to_owned()
    } else {
        provider.to_owned()
    };
    let bin = tokio::task::spawn_blocking(move || find_binary(&bin_name, &extra))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| (400, format!("{provider} 未安装, 请先安装其客户端")))?;

    if provider == "cpolar" && !token.is_empty() {
        let out = run_bounded_output(&bin, &["authtoken", token], 15)
            .await
            .map_err(|e| {
                (
                    500,
                    redact_secret(&format!("cpolar authtoken failed: {e}"), token),
                )
            })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err((
                400,
                redact_secret(
                    if err.is_empty() {
                        "cpolar authtoken failed"
                    } else {
                        &err
                    },
                    token,
                ),
            ));
        }
    }

    let rendered = render_start_command(start_cmd, token, port, cfg!(windows));
    let log_file = std::env::temp_dir().join(format!("multicc-{provider}.log"));
    let log_display = log_file.to_string_lossy().into_owned();

    #[cfg(unix)]
    {
        let bin_str = bin.to_string_lossy();
        let shell = format!(
            "pkill -f {} 2>/dev/null; sleep 1; nohup {} > {} 2>&1 < /dev/null &",
            shell_quote(&bin_str),
            rendered,
            shell_quote(&log_display),
        );
        let status = tokio::time::timeout(
            Duration::from_secs(15),
            Command::new("/bin/bash")
                .args(["-c", &shell])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .status(),
        )
        .await
        .map_err(|_| (500, "后台启动超时".to_owned()))?
        .map_err(|e| (500, redact_secret(&format!("后台启动失败: {e}"), token)))?;
        if !status.success() {
            return Err((400, "后台启动失败".to_owned()));
        }
    }
    #[cfg(not(unix))]
    {
        let _ = &bin;
        let sink = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_file)
            .map_err(|e| (500, format!("打开隧道日志失败: {e}")))?;
        let stderr_sink = sink
            .try_clone()
            .map_err(|e| (500, format!("打开隧道日志失败: {e}")))?;
        let mut cmd = Command::new("cmd.exe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.args(["/D", "/S", "/C"]);
            cmd.as_std_mut().raw_arg(format!("\"{rendered}\""));
            cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
        }
        #[cfg(not(windows))]
        {
            cmd.args(["/C", &rendered]);
        }
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::from(sink))
            .stderr(Stdio::from(stderr_sink))
            .spawn()
            .map_err(|e| (500, redact_secret(&format!("后台启动失败: {e}"), token)))?;
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
    }

    Ok(format!(
        "已后台启动 {} (日志 {log_display})",
        display_name(provider)
    ))
}

pub(super) async fn restart_provider(
    app: &Arc<App>,
    provider: &str,
) -> Result<Value, (u16, String)> {
    let provider = provider.trim();
    if !PROVIDERS.contains(&provider) {
        return Err((400, "unknown provider".to_owned()));
    }
    let cfg = config(app)
        .await
        .map_err(|_| (500, "cannot read tunnel settings".to_owned()))?;
    restart_configured(app, provider, &cfg, false).await
}

async fn restart_configured(
    app: &Arc<App>,
    provider: &str,
    cfg: &Value,
    automatic: bool,
) -> Result<Value, (u16, String)> {
    let secret = cfg[provider]["authtoken"].as_str().unwrap_or("");
    let result = match provider {
        "phddns" => restart_phddns().await,
        "tailscale" => restart_tailscale(cfg).await,
        // Never fall back to the process-wide CLI restart after a failed URL probe.
        "sakurafrp"
            if automatic
                || sakura_launcher_app(&app.home_dir, cfg[provider]["startCmd"].as_str())
                    .is_some() =>
        {
            #[cfg(target_os = "macos")]
            {
                sakura_repair::restart(&app.home_dir, &cfg[provider])
                    .await
                    .map_err(|msg| (409, msg.to_owned()))
            }
            #[cfg(not(target_os = "macos"))]
            Err((409, "无法安全定位单条樱花隧道，已跳过自动重启".to_owned()))
        }
        "natapp" | "cpolar" | "sakurafrp" => restart_cli_provider(app, provider, cfg).await,
        _ => Err((400, "unknown provider".to_owned())),
    };
    let now = now_ms();
    match result {
        Ok(message) => {
            with_monitor_state(&app.data_root, |state| {
                let rt = state.providers.entry(provider.to_owned()).or_default();
                rt.prune(now);
                rt.last_restart_at = Some(now);
                rt.last_action = message.clone();
                rt.fail_streak = 0;
                rt.restart_times.push(now);
            });
            Ok(json!({
                "ok": true,
                "provider": provider,
                "status": "restarted",
                "message": message,
            }))
        }
        Err((code, err)) => {
            let safe_err = redact_secret(&err, secret);
            with_monitor_state(&app.data_root, |state| {
                let rt = state.providers.entry(provider.to_owned()).or_default();
                rt.last_action = format!("重启失败: {safe_err}");
            });
            Err((code, safe_err))
        }
    }
}

fn parse_bound_nyat_url(raw: &str) -> Option<String> {
    let trimmed = js_trim(raw);
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let stripped = if lower.starts_with("https://") {
        &trimmed[8..]
    } else if lower.starts_with("http://") {
        &trimmed[7..]
    } else {
        trimmed
    };
    let host = stripped.split('/').next().unwrap_or("");
    let prefix = host
        .to_ascii_lowercase()
        .strip_suffix(".nyat.app")?
        .to_owned();
    let valid = prefix
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphanumeric)
        && prefix
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'));
    valid.then(|| format!("https://{host}"))
}

fn id_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

async fn discover_sakura_url(
    app: &App,
    cfg: &Value,
    bound_domain: &str,
) -> Result<String, (u16, String)> {
    let token = match cfg["sakurafrp"]["authtoken"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        Some(token) => Some(token.to_owned()),
        None if cfg!(target_os = "macos") => {
            sakura_launcher::read_launcher_token_bounded(
                sakura_launcher::default_config_path(&app.home_dir),
                sakura_launcher::DEFAULT_FS_PROBE_TIMEOUT,
            )
            .await
        }
        None => None,
    };
    let Some(token) = token else {
        return Err((400, "no_token".to_owned()));
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("multicc")
        .build()
        .map_err(|_| (500, "api_error".to_owned()))?;
    let fetch = |endpoint: &str| {
        let req = client
            .get(format!("https://api.natfrp.com/v4/{endpoint}"))
            .bearer_auth(&token);
        async move { req.send().await?.error_for_status()?.json::<Value>().await }
    };
    let (tunnels, nodes) = tokio::try_join!(fetch("tunnels"), fetch("nodes"))
        .map_err(|_| (400, "api_error".to_owned()))?;
    let tunnels = tunnels.as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(tunnel) = tunnels
        .iter()
        .find(|t| multicc_core::js::serde::truthy(&t["online"]))
        .or_else(|| tunnels.first())
    else {
        return Err((400, "no_tunnel".to_owned()));
    };
    let node_id = id_text(&tunnel["node"]);
    let host = nodes[&node_id]["host"].as_str().unwrap_or_default();
    let remote = id_text(&tunnel["remote"]);
    let auto_https = tunnel["extra"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .contains("auto_https");
    if host.is_empty() || remote.is_empty() {
        return Err((400, "underivable".to_owned()));
    }
    if auto_https {
        parse_bound_nyat_url(bound_domain).ok_or_else(|| (400, "bound_domain_required".to_owned()))
    } else {
        Ok(format!("http://{host}:{remote}"))
    }
}

pub(super) async fn set_sakurafrp_public_url(
    app: &Arc<App>,
    body: &Value,
) -> Result<Value, (u16, String)> {
    let direct_url = body.get("url").and_then(Value::as_str).map(js_trim);
    let resolved_url = if let Some(raw_url) = direct_url.filter(|s| !s.is_empty()) {
        if !valid_http_url(raw_url) {
            return Err((400, "sakurafrp.url must be an http(s) URL".to_owned()));
        }
        raw_url.to_owned()
    } else {
        let cfg = config(app)
            .await
            .map_err(|_| (500, "cannot read tunnel settings".to_owned()))?;
        let bound_domain = body
            .get("boundDomain")
            .and_then(Value::as_str)
            .unwrap_or("");
        discover_sakura_url(app, &cfg, bound_domain).await?
    };

    let path = app.data_root.join("tunnel-config.json");
    let url_to_save = resolved_url.clone();
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut cfg = read_config(&path)?;
        cfg["sakurafrp"]["url"] = json!(url_to_save);
        state_file::write_json_atomic(&path, &cfg)?;
        Ok(())
    })
    .await
    .map_err(|_| (500, "cannot save tunnel settings".to_owned()))?
    .map_err(|_| (500, "cannot save tunnel settings".to_owned()))?;

    Ok(json!({ "ok": true, "url": resolved_url }))
}

pub(super) async fn toggle_funnel(app: &Arc<App>, body: &Value) -> Result<Value, (u16, String)> {
    let Some(on) = body.get("on").and_then(Value::as_bool) else {
        return Err((400, "on must be a boolean".to_owned()));
    };
    if on {
        let has_token = app
            .auth
            .with_local_runtime(|auth| !auth.secret.is_empty())
            .unwrap_or(false);
        if !has_token {
            return Err((400, "开启公网 Funnel 前必须先设置 ACCESS_TOKEN".to_owned()));
        }
    }
    let port: u32 = match body.get("port") {
        None => 3000,
        Some(value) => value
            .as_f64()
            .filter(|n| n.fract() == 0. && (1.0..=65_535.0).contains(n))
            .map(|n| n as u32)
            .ok_or_else(|| {
                (
                    400,
                    "port must be an integer between 1 and 65535".to_owned(),
                )
            })?,
    };

    let previous = config(app).await.ok();
    let port_str = port.to_string();
    let args: Vec<&str> = if on {
        vec!["funnel", "--bg", &port_str]
    } else {
        vec!["funnel", "reset"]
    };
    run_tailscale_cmd(&args)
        .await
        .map_err(|(code, detail)| (code, format!("Funnel 操作失败: {detail}")))?;

    let path = app.data_root.join("tunnel-config.json");
    let persisted = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut cfg = read_config(&path)?;
        cfg["tailscale"]["funnel"] = json!(on);
        cfg["tailscale"]["funnelPort"] = json!(port);
        state_file::write_json_atomic(&path, &cfg)?;
        Ok(())
    })
    .await;

    if !matches!(persisted, Ok(Ok(()))) {
        // Best-effort rollback of tailscale funnel mapping if config persistence failed.
        if let Some(prev) = previous {
            let prev_on = prev["tailscale"]["funnel"] == true;
            let prev_port = prev["tailscale"]["funnelPort"]
                .as_u64()
                .filter(|p| (1..=65_535).contains(p))
                .unwrap_or(3000)
                .to_string();
            let rollback_args: Vec<&str> = if prev_on {
                vec!["funnel", "--bg", &prev_port]
            } else {
                vec!["funnel", "reset"]
            };
            let _ = run_tailscale_cmd(&rollback_args).await;
        }
        return Err((500, "cannot save tunnel settings".to_owned()));
    }

    let funnel_status = run_tailscale_cmd(&["funnel", "status"])
        .await
        .unwrap_or_default();
    let message = if on {
        format!("已开启 Funnel 公网访问 (端口 {port})")
    } else {
        "已关闭所有 Funnel".to_owned()
    };

    Ok(json!({
        "ok": true,
        "on": on,
        "port": port,
        "message": message,
        "status": funnel_status,
    }))
}

async fn probe_http_url(url: &str) -> (bool, Option<u16>, &'static str) {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .redirect(reqwest::redirect::Policy::limited(3))
        .user_agent("multicc-tunnel-monitor")
        .build()
    else {
        return (false, None, "probe_internal_error");
    };
    match client.get(url).send().await {
        Ok(resp) => {
            let code = resp.status().as_u16();
            if (200..400).contains(&code) {
                (true, Some(code), "")
            } else {
                (false, Some(code), "probe_failed")
            }
        }
        Err(_) => (false, None, "probe_failed"),
    }
}

async fn probe_provider(provider: &str, cfg: &Value) -> Option<(bool, Option<u16>, &'static str)> {
    let pc = &cfg[provider];
    let enabled = pc["enabled"] == true;
    let url = pc["url"].as_str().map(js_trim).unwrap_or("");
    if provider == "tailscale" && pc["funnel"] == true {
        if !url.is_empty() && valid_http_url(url) {
            return Some(probe_http_url(url).await);
        }
        return match run_tailscale_cmd(&["funnel", "status"]).await {
            Ok(out) if out.contains("https://") || out.contains("Funnel on") => {
                Some((true, Some(200), ""))
            }
            Ok(_) => Some((false, None, "funnel_mapping_missing")),
            Err(_) => Some((false, None, "funnel_status_unavailable")),
        };
    }
    if enabled && !url.is_empty() && valid_http_url(url) {
        return Some(probe_http_url(url).await);
    }
    None
}

/// Background tunnel health monitor and bounded auto-restart loop for `--no-node` mode.
pub async fn run_monitor_loop(app: Arc<App>) {
    // Allow initial startup to finish binding before first probe.
    tokio::time::sleep(Duration::from_secs(10)).await;
    loop {
        let cfg = match config(&app).await {
            Ok(cfg) => cfg,
            Err(_) => {
                with_monitor_state(&app.data_root, |state| state.running = false);
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let interval_sec = cfg["intervalSec"]
            .as_u64()
            .filter(|s| (10..=2_147_483).contains(s))
            .unwrap_or(30);
        let fail_threshold = cfg["failThreshold"]
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .unwrap_or(u64::from(DEFAULT_FAIL_THRESHOLD)) as u32;
        let cooldown_ms = cfg["restartCooldownSec"]
            .as_u64()
            .filter(|s| *s <= 86_400)
            .unwrap_or(120) as i64
            * 1000;
        let max_restarts_per_hour = cfg["maxRestartsPerHour"]
            .as_u64()
            .filter(|n| (1..=100).contains(n))
            .unwrap_or(5) as usize;

        let any_active = cfg["tailscale"]["funnel"] == true
            || PROVIDERS.iter().any(|name| cfg[name]["enabled"] == true);
        with_monitor_state(&app.data_root, |state| state.running = any_active);

        if any_active {
            for provider in PROVIDERS {
                let Some((healthy, http_code, err_code)) = probe_provider(provider, &cfg).await
                else {
                    continue;
                };
                let now = now_ms();
                let pc = &cfg[provider];
                let monitor_only = pc["monitorOnly"] == true;
                let enabled = pc["enabled"] == true;

                let should_restart = with_monitor_state(&app.data_root, |state| {
                    let rt = state.providers.entry(provider.to_owned()).or_default();
                    rt.prune(now);
                    rt.last_check_at = Some(now);
                    rt.last_http_code = http_code;
                    rt.healthy = Some(healthy);
                    rt.probe_verdict = if healthy {
                        "healthy".to_owned()
                    } else {
                        "unhealthy".to_owned()
                    };
                    rt.probe_error = err_code.to_owned();
                    if !rt.record_probe(pc["url"].as_str().unwrap_or(""), healthy, fail_threshold) {
                        return false;
                    }
                    if !enabled || monitor_only {
                        rt.last_action = if !enabled {
                            "仅观察：自动修复监控未启用".to_owned()
                        } else {
                            "仅监控：探活异常，按设置不自动重启".to_owned()
                        };
                        return false;
                    }
                    if let Some(last_restart) = rt.last_restart_at {
                        let elapsed = now - last_restart;
                        if elapsed < cooldown_ms {
                            let wait_sec = ((cooldown_ms - elapsed) + 999) / 1000;
                            rt.last_action = format!("自动重启冷却中（剩余 {wait_sec}s）");
                            return false;
                        }
                    }
                    if rt.restart_times.len() >= max_restarts_per_hour {
                        rt.last_action =
                            format!("已达每小时自动重启上限（{max_restarts_per_hour}）");
                        return false;
                    }
                    true
                });

                if should_restart {
                    let _guard = app.host_ops_write.clone().lock_owned().await;
                    // The probe may have been in flight when its URL or policy changed.
                    if config(&app).await.is_ok_and(|current| current == cfg) {
                        let _ = restart_configured(&app, provider, &cfg, true).await;
                    }
                }
            }
        }

        tokio::time::sleep(Duration::from_secs(interval_sec)).await;
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    #[test]
    fn four_consecutive_failures_of_the_same_url_are_required_by_default() {
        assert_eq!(defaults()["failThreshold"], 4);
        let mut rt = ProviderRuntime::default();
        for _ in 0..3 {
            assert!(!rt.record_probe("a", false, DEFAULT_FAIL_THRESHOLD));
        }
        assert!(!rt.record_probe("a", true, DEFAULT_FAIL_THRESHOLD));
        assert!(!rt.record_probe("a", false, DEFAULT_FAIL_THRESHOLD));
        for _ in 0..3 {
            assert!(!rt.record_probe("b", false, DEFAULT_FAIL_THRESHOLD));
        }
        assert!(rt.record_probe("b", false, DEFAULT_FAIL_THRESHOLD));
        assert!(!rt.record_probe("b", true, DEFAULT_FAIL_THRESHOLD));
        assert_eq!(rt.fail_streak, 0);
        assert!(rt.record_probe("b", false, 1));
    }

    #[test]
    fn render_start_command_uses_windows_double_quotes_for_authtoken() {
        assert_eq!(
            render_start_command(
                "natapp -authtoken={authtoken} -port={port}",
                "tok-123",
                3000,
                true
            ),
            r#"natapp -authtoken="tok-123" -port=3000"#
        );
        assert_eq!(
            render_start_command(
                "natapp -authtoken={authtoken} -port={port}",
                "tok-123",
                3000,
                false
            ),
            "natapp -authtoken='tok-123' -port=3000"
        );
    }
}
