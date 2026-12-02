//! One-shot Claude native lane CLI bridge (`multicc-gateway claude-sdk-bridge`).
//! Replaces `src/cli-adapters/claude-agent-sdk-bridge.mjs`.

use multicc_core::claude_models::{sdk_executable, sdk_packages};
use multicc_core::claude_process::{ClaudeProcess, Event};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Debug, Default)]
struct ParsedArgs {
    session_id: Option<String>,
    resume: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    agent: Option<String>,
    system_prompt: Option<String>,
    settings: Option<String>,
    max_turns: Option<i64>,
    disallowed_tools: Vec<String>,
    router_node: Option<String>,
    router_script: Option<String>,
    package_root: Option<String>,
    prompt: String,
}

fn parse_args(argv: &[String]) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        if arg == "--" {
            parsed.prompt = argv[i + 1..].join(" ");
            break;
        }
        let next = |idx: &mut usize, flag: &str| -> Result<String, String> {
            *idx += 1;
            argv.get(*idx)
                .cloned()
                .ok_or_else(|| format!("missing value for {flag}"))
        };
        match arg {
            "--session-id" => parsed.session_id = Some(next(&mut i, arg)?),
            "--resume" => parsed.resume = Some(next(&mut i, arg)?),
            "--model" => parsed.model = Some(next(&mut i, arg)?),
            "--effort" => parsed.effort = Some(next(&mut i, arg)?),
            "--agent" => parsed.agent = Some(next(&mut i, arg)?),
            "--system-prompt" => parsed.system_prompt = Some(next(&mut i, arg)?),
            "--settings" => parsed.settings = Some(next(&mut i, arg)?),
            "--max-turns" => {
                let raw = next(&mut i, arg)?;
                parsed.max_turns = raw.trim().parse::<i64>().ok();
            }
            "--disallowed-tools-json" => {
                let raw = next(&mut i, arg)?;
                let val: Value = serde_json::from_str(&raw)
                    .map_err(|_| "invalid --disallowed-tools-json".to_string())?;
                let arr = val
                    .as_array()
                    .ok_or_else(|| "invalid --disallowed-tools-json".to_string())?;
                let mut tools = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .ok_or_else(|| "invalid --disallowed-tools-json".to_string())?;
                    tools.push(s.to_string());
                }
                parsed.disallowed_tools = tools;
            }
            "--router-node" => parsed.router_node = Some(next(&mut i, arg)?),
            "--router-script" => parsed.router_script = Some(next(&mut i, arg)?),
            "--package-root" => parsed.package_root = Some(next(&mut i, arg)?),
            other => return Err(format!("unknown argument: {other}")),
        }
        i += 1;
    }
    if parsed.prompt.is_empty() {
        return Err("prompt is required".to_string());
    }
    if parsed.session_id.is_some() && parsed.resume.is_some() {
        return Err("--session-id and --resume are mutually exclusive".to_string());
    }
    Ok(parsed)
}

fn current_platform_arch() -> (&'static str, &'static str) {
    let platform = match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        "linux" => "linux",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    (platform, arch)
}

/// Resolve the Claude Code binary bundled with the agent SDK.
///
/// `package_root` is the MultiCC package directory reported by the Node host
/// (the addon may live in a shared prebuilt cache and cwd is the workspace, so
/// neither the gateway executable directory nor cwd can locate `node_modules`).
fn find_bundled_claude_binary(package_root: Option<&str>) -> Option<String> {
    if let Some(configured) = std::env::var_os("MULTICC_CLAUDE_BIN").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(&configured);
        if path.exists() {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    let (platform, arch) = current_platform_arch();
    let exe = sdk_executable(platform);
    let pkgs: Vec<String> = sdk_packages(platform, arch).collect();

    if let Some(root) = package_root.map(str::trim).filter(|s| !s.is_empty()) {
        let mut dir: Option<&Path> = Some(Path::new(root));
        for _ in 0..6 {
            let d = dir?;
            for pkg in &pkgs {
                let base = d.join("node_modules").join(pkg);
                let candidate = base.join(exe);
                // Require the package manifest too, mirroring core bundled_sdk_binary.
                if base.join("package.json").is_file() && candidate.exists() {
                    return Some(candidate.to_string_lossy().into_owned());
                }
            }
            dir = d.parent();
        }
    }

    // Search upward from the gateway executable (e.g. native/prebuilt/<target>/multicc-gateway)
    // and from current_dir for node_modules/<pkg>/<exe>.
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cur_exe) = std::env::current_exe() {
        let mut dir = cur_exe.parent();
        for _ in 0..6 {
            if let Some(d) = dir {
                roots.push(d.to_path_buf());
                dir = d.parent();
            } else {
                break;
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let mut dir: Option<&Path> = Some(cwd.as_path());
        for _ in 0..6 {
            if let Some(d) = dir {
                roots.push(d.to_path_buf());
                dir = d.parent();
            } else {
                break;
            }
        }
    }

    for root in roots {
        for pkg in &pkgs {
            let candidate = root.join("node_modules").join(pkg).join(exe);
            if candidate.exists() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn random_uuid_v4() -> String {
    let mut bytes = [0u8; 16];
    let _ = getrandom::fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11],
        bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn make_private_temp_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    for _ in 0..16 {
        let mut suffix = [0u8; 6];
        let _ = getrandom::fill(&mut suffix);
        let hex: String = suffix.iter().map(|b| format!("{b:02x}")).collect();
        let dir = base.join(format!("multicc-sdk-{hex}"));
        if std::fs::create_dir(&dir).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
            }
            return Ok(dir);
        }
    }
    Err("failed to create private settings temp directory".to_string())
}

fn is_main_result(msg: &Value) -> bool {
    msg.get("type").and_then(Value::as_str) == Some("result")
        && msg.get("parent_tool_use_id").is_none_or(Value::is_null)
        && msg
            .get("origin")
            .and_then(|o| o.get("kind"))
            .and_then(Value::as_str)
            != Some("task-notification")
}

fn write_json_line(value: &Value) {
    if let Ok(line) = serde_json::to_string(value) {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(line.as_bytes());
        let _ = handle.write_all(b"\n");
        let _ = handle.flush();
    }
}

#[derive(Default)]
struct RunState {
    failure: Option<String>,
    exited: bool,
    exit_code: Option<i32>,
    exit_signal: Option<String>,
    settled: bool,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn run_inner(argv: &[String]) -> Result<(), String> {
    let parsed = parse_args(argv)?;
    let settings: Value = if let Some(ref settings_path) = parsed.settings {
        let raw = std::fs::read_to_string(settings_path)
            .map_err(|e| format!("failed to read settings {settings_path}: {e}"))?;
        serde_json::from_str(&raw).map_err(|e| format!("invalid settings JSON: {e}"))?
    } else {
        json!({})
    };
    let dir_guard = TempDirGuard(make_private_temp_dir()?);
    let settings_path = dir_guard.0.join("settings.json");

    let cwd = std::env::current_dir()
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .into_owned();
    let mut env_map = Map::new();
    for (k, v) in std::env::vars() {
        env_map.insert(k, Value::String(v));
    }

    let binary = find_bundled_claude_binary(parsed.package_root.as_deref())
        .ok_or_else(|| "Bundled Claude Code binary is not available".to_string())?;

    let mut config = Map::new();
    config.insert("cwd".into(), Value::String(cwd));
    config.insert("env".into(), Value::Object(env_map));
    config.insert("settings".into(), settings);
    config.insert(
        "settingsPath".into(),
        Value::String(settings_path.to_string_lossy().into_owned()),
    );
    config.insert("includePartialMessages".into(), Value::Bool(true));
    config.insert(
        "permissionMode".into(),
        Value::String("bypassPermissions".into()),
    );
    config.insert("allowDangerouslySkipPermissions".into(), Value::Bool(true));
    config.insert("hookCallback".into(), Value::Bool(false));
    config.insert("binary".into(), Value::String(binary));
    config.insert("binaryArgs".into(), Value::Array(vec![]));

    let mut effective_session_id = String::new();
    if let Some(ref sid) = parsed.session_id {
        effective_session_id = sid.clone();
        config.insert("sessionId".into(), Value::String(sid.clone()));
    }
    if let Some(ref res) = parsed.resume {
        effective_session_id = res.clone();
        config.insert("sessionId".into(), Value::String(res.clone()));
        config.insert("resume".into(), Value::Bool(true));
    }
    if let Some(ref model) = parsed.model {
        config.insert("model".into(), Value::String(model.clone()));
    }
    if let Some(ref effort) = parsed.effort {
        config.insert("effort".into(), Value::String(effort.clone()));
    }
    if let Some(ref agent) = parsed.agent {
        config.insert("agent".into(), Value::String(agent.clone()));
    }
    if let Some(max_turns) = parsed.max_turns.filter(|&n| n > 0) {
        config.insert("maxTurns".into(), json!(max_turns));
    }
    if let Some(ref sys) = parsed.system_prompt {
        config.insert("systemPromptAppend".into(), Value::String(sys.clone()));
    }
    if !parsed.disallowed_tools.is_empty() {
        config.insert("disallowedTools".into(), json!(parsed.disallowed_tools));
    }
    if let (Some(ref node), Some(ref script)) = (&parsed.router_node, &parsed.router_script) {
        config.insert(
            "mcpServers".into(),
            json!({
                "multicc_router": {
                    "command": node,
                    "args": [script],
                }
            }),
        );
    }

    let state = Arc::new(Mutex::new(RunState::default()));
    let notify = Arc::new(Notify::new());
    let lane_holder: Arc<Mutex<Option<Arc<ClaudeProcess>>>> = Arc::new(Mutex::new(None));

    let st_cb = state.clone();
    let nt_cb = notify.clone();
    let lh_cb = lane_holder.clone();
    let lane = Arc::new(ClaudeProcess::new(move |event| match event {
        Event::Message(line) => match serde_json::from_str::<Value>(&line) {
            Ok(msg) => {
                write_json_line(&msg);
                if is_main_result(&msg) {
                    let mut guard = st_cb.lock().unwrap();
                    guard.settled = true;
                    nt_cb.notify_waiters();
                }
            }
            Err(err) => {
                let mut guard = st_cb.lock().unwrap();
                guard.failure = Some(err.to_string());
                guard.settled = true;
                nt_cb.notify_waiters();
            }
        },
        Event::HookCallback { request_id, .. } => {
            if let Some(proc) = lh_cb.lock().unwrap().as_ref() {
                let _ = proc.respond_control(request_id, "{}".to_string());
            }
        }
        Event::ControlCancel { .. } => {}
        Event::Error(err) => {
            let mut guard = st_cb.lock().unwrap();
            guard.failure = Some(if err.is_empty() {
                "Claude Code protocol error".to_string()
            } else {
                err
            });
            guard.settled = true;
            nt_cb.notify_waiters();
        }
        Event::Exit { code, signal, .. } => {
            let mut guard = st_cb.lock().unwrap();
            guard.exited = true;
            guard.exit_code = code;
            guard.exit_signal = signal;
            guard.settled = true;
            nt_cb.notify_waiters();
        }
    }));
    *lane_holder.lock().unwrap() = Some(lane.clone());

    let mut startup_error: Option<String> = None;
    let config_json = Value::Object(config).to_string();
    match lane.start(&config_json).await {
        Ok(_) => {
            let user = json!({
                "type": "user",
                "session_id": if effective_session_id.is_empty() { Value::Null } else { Value::String(effective_session_id) },
                "uuid": random_uuid_v4(),
                "parent_tool_use_id": Value::Null,
                "message": {
                    "role": "user",
                    "content": [{ "type": "text", "text": parsed.prompt }],
                }
            });
            if let Err(err) = lane.send_user(user.to_string()).await {
                startup_error = Some(err.to_string());
            } else {
                loop {
                    let notified = notify.notified();
                    if state.lock().unwrap().settled {
                        break;
                    }
                    notified.await;
                }
            }
        }
        Err(err) => {
            startup_error = Some(err.to_string());
        }
    }

    lane.close_input();
    for _ in 0..40 {
        if state.lock().unwrap().exited {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !state.lock().unwrap().exited {
        lane.kill(Some("SIGTERM".to_string()));
        for _ in 0..20 {
            if state.lock().unwrap().exited {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    let tail = lane.stderr_tail();
    let suffix = if tail.trim().is_empty() {
        String::new()
    } else {
        format!("\n{}", tail.trim())
    };
    let (exit_code, exit_signal, failure) = {
        let guard = state.lock().unwrap();
        (
            guard.exit_code,
            guard.exit_signal.clone(),
            guard.failure.clone(),
        )
    };
    if let Some(code) = exit_code.filter(|&c| c != 0) {
        return Err(format!(
            "Claude Code process exited with code {code}{suffix}"
        ));
    }
    if let Some(sig) = exit_signal {
        return Err(format!("Claude Code process terminated by {sig}{suffix}"));
    }
    if let Some(err) = failure {
        return Err(err);
    }
    if let Some(err) = startup_error {
        return Err(err);
    }
    Ok(())
}

pub async fn serve(args: &[String]) -> i32 {
    match run_inner(args).await {
        Ok(()) => 0,
        Err(message) => {
            let clipped: String = message.chars().take(4000).collect();
            write_json_line(&json!({
                "type": "system",
                "subtype": "sdk_error",
                "error": clipped,
            }));
            eprintln!("[claude] {message}");
            1
        }
    }
}
