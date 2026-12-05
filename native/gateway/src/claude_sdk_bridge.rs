//! One-shot Claude native lane CLI bridge (`multicc-gateway claude-sdk-bridge`).
//! Replaces `src/cli-adapters/claude-agent-sdk-bridge.mjs`.

use multicc_core::claude_lane::LaunchInput;
use multicc_core::claude_models::{sdk_executable, sdk_packages};
use multicc_core::claude_process::{ClaudeProcess, Event, StartInput};
use serde_json::{json, Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

use crate::cli_relay_bridge::RouterMcpSpec;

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
    router_mcp: bool,
    package_root: Option<String>,
    prompt: String,
}

fn parse_args(argv: &[String]) -> Result<ParsedArgs, String> {
    let mut parsed = ParsedArgs::default();
    let mut legacy_router_node = false;
    let mut legacy_router_script = false;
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
            "--router-mcp" => parsed.router_mcp = true,
            "--router-node" => legacy_router_node = !next(&mut i, arg)?.is_empty(),
            "--router-script" => legacy_router_script = !next(&mut i, arg)?.is_empty(),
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
    parsed.router_mcp |= legacy_router_node && legacy_router_script;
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
/// The package root is optional when the vendor binary can be located from
/// the gateway executable, current directory or installed CLI.
fn find_bundled_claude_binary(package_root: Option<&str>) -> Option<String> {
    if let Some(configured) = std::env::var_os("MULTICC_CLAUDE_BIN").filter(|s| !s.is_empty()) {
        let path = PathBuf::from(&configured);
        if crate::cli_bin::is_runnable_file(&path) {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    let (platform, arch) = current_platform_arch();
    let exe = sdk_executable(platform);
    let pkgs: Vec<String> = sdk_packages(platform, arch).collect();

    if let Some(root) = package_root.map(str::trim).filter(|s| !s.is_empty()) {
        let mut dir: Option<&Path> = Some(Path::new(root));
        for _ in 0..6 {
            let Some(d) = dir else { break };
            for pkg in &pkgs {
                let base = d.join("node_modules").join(pkg);
                let candidate = base.join(exe);
                // Require the package manifest too, mirroring core bundled_sdk_binary.
                if base.join("package.json").is_file()
                    && crate::cli_bin::is_runnable_file(&candidate)
                {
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
            if crate::cli_bin::is_runnable_file(&candidate) {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    let binary = crate::cli_bin::resolve_claude_bin();
    crate::cli_bin::is_resolved_runnable(&binary).then(|| binary.to_string_lossy().into_owned())
}

fn make_private_temp_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    for _ in 0..16 {
        let mut suffix = [0u8; 6];
        getrandom::fill(&mut suffix).map_err(|err| err.to_string())?;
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
    main_result: bool,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn run_inner(argv: &[String]) -> Result<(), String> {
    multicc_core::writer_group::cloak_inherited_guard_fd();
    let parsed = parse_args(argv)?;
    let settings: Value = if let Some(ref settings_path) = parsed.settings {
        let raw = tokio::fs::read_to_string(settings_path)
            .await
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
        if k != multicc_core::writer_group::WRITER_GUARD_FD_ENV {
            env_map.insert(k, Value::String(v));
        }
    }

    let binary = find_bundled_claude_binary(parsed.package_root.as_deref())
        .ok_or_else(|| "Bundled Claude Code binary is not available".to_string())?;

    let resume = parsed.resume.is_some();
    let effective_session_id = parsed.resume.or(parsed.session_id).unwrap_or_default();
    let mcp_servers = if parsed.router_mcp {
        Some(json!({"multicc_router": RouterMcpSpec::native()?.stdio_config()}))
    } else {
        None
    };
    let config = StartInput {
        binary,
        cwd: Some(cwd),
        launch: LaunchInput {
            session_id: effective_session_id.clone(),
            resume,
            model: parsed.model,
            effort: parsed.effort,
            agent: parsed.agent,
            max_turns: parsed.max_turns.filter(|&value| value > 0),
            disallowed_tools: parsed.disallowed_tools,
            mcp_servers,
            system_prompt_append: parsed.system_prompt,
            settings,
            env: env_map,
            settings_path: settings_path.to_string_lossy().into_owned(),
            include_partial_messages: true,
            permission_mode: Some("bypassPermissions".into()),
            allow_dangerously_skip_permissions: true,
            ..Default::default()
        },
        ..Default::default()
    };

    let state = Arc::new(Mutex::new(RunState::default()));
    let notify = Arc::new(Notify::new());
    let lane_holder = Arc::new(Mutex::new(std::sync::Weak::<ClaudeProcess>::new()));

    let st_cb = state.clone();
    let nt_cb = notify.clone();
    let lh_cb = lane_holder.clone();
    let lane = Arc::new(ClaudeProcess::new(move |event| match event {
        Event::Message(line) => match serde_json::from_str::<Value>(&line) {
            Ok(msg) => {
                write_json_line(&msg);
                if is_main_result(&msg) {
                    let mut guard = st_cb.lock().unwrap();
                    guard.main_result = true;
                    guard.settled = true;
                    nt_cb.notify_one();
                }
            }
            Err(err) => {
                let mut guard = st_cb.lock().unwrap();
                guard.failure = Some(err.to_string());
                guard.settled = true;
                nt_cb.notify_one();
            }
        },
        Event::HookCallback { request_id, .. } => {
            if let Some(proc) = lh_cb.lock().unwrap().upgrade() {
                let _ = proc.respond_control_error(request_id, "hook is not registered".into());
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
            nt_cb.notify_one();
        }
        Event::Exit { code, signal, .. } => {
            let mut guard = st_cb.lock().unwrap();
            guard.exited = true;
            guard.exit_code = code;
            guard.exit_signal = signal;
            guard.settled = true;
            nt_cb.notify_one();
        }
    }));
    *lane_holder.lock().unwrap() = Arc::downgrade(&lane);

    let run = async {
        lane.start_native(config)
            .await
            .map_err(|err| err.to_string())?;
        let user = json!({
            "type": "user",
            "session_id": if effective_session_id.is_empty() { Value::Null } else { Value::String(effective_session_id) },
            "uuid": multicc_core::random_id::random_uuid_v4().map_err(|err| err.to_string())?,
            "parent_tool_use_id": Value::Null,
            "message": {
                "role": "user",
                "content": [{ "type": "text", "text": parsed.prompt }],
            }
        });
        lane.send_user(user.to_string())
            .await
            .map_err(|err| err.to_string())?;
        while !state.lock().unwrap().settled {
            notify.notified().await;
        }
        Ok::<(), String>(())
    };
    let run_result = tokio::select! {
        result = run => result,
        result = shutdown_signal() => {
            result.and(Err("Claude Code run interrupted".into()))
        }
    };

    lane.close_input();
    for _ in 0..40 {
        if state.lock().unwrap().exited {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if lane.alive() {
        lane.kill(Some("SIGTERM".to_string()));
        for _ in 0..20 {
            if state.lock().unwrap().exited {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    if lane.alive() {
        lane.kill(Some("SIGKILL".to_string()));
        for _ in 0..20 {
            if !lane.alive() {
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
    let (exit_code, exit_signal, failure, main_result) = {
        let guard = state.lock().unwrap();
        (
            guard.exit_code,
            guard.exit_signal.clone(),
            guard.failure.clone(),
            guard.main_result,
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
    run_result?;
    if !main_result {
        return Err(format!("Claude Code exited without a result{suffix}"));
    }
    if lane.alive() {
        return Err("Claude Code did not stop after the turn".into());
    }
    Ok(())
}

async fn shutdown_signal() -> Result<(), String> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate()).map_err(|err| err.to_string())?;
        let mut interrupt = signal(SignalKind::interrupt()).map_err(|err| err.to_string())?;
        tokio::select! {
            _ = terminate.recv() => (),
            _ = interrupt.recv() => (),
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.map_err(|err| err.to_string())
    }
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
