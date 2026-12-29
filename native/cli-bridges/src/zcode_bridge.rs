//! Native ZCode protocol bridge CLI (`multicc-gateway zcode-bridge`).
//! Replaces `src/cli-adapters/zcode-bridge.cjs`.

use multicc_core::background_hold::hold_max_ms;
use multicc_core::zcode_app_server::{
    build_runtime_model, is_zcode_script_path, is_zcode_session_id, runtime_preferences,
    zcode_builtin_provider_config, BackgroundTaskTracker, TurnDone, ZcodeTurnMapper, DEFAULT_MODE,
    DELIVERY_KIND, PROTOCOL_CLIENT_ID, TERMINAL_ERROR_CODE,
};
use multicc_core::zcode_engine::DEFAULT_ENGINE;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command as TokioCommand};
use tokio::sync::{mpsc, oneshot};

const HANDSHAKE_TIMEOUT_MS: u64 = 20_000;
const REQUEST_TIMEOUT_MS: u64 = 30_000;
const STOP_SETTLE_MS: u64 = 900;
const KILL_ESCALATE_MS: u64 = 250;
const FALLBACK_DISPOSE_MS: u64 = 500;
const HOLD_OVERRUN_MS: u64 = 10 * 60 * 1000;
const TURN_END: &str = "multicc_turn_end";
const BACKGROUND: &str = "multicc_background";

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn emit(value: &Value) {
    if let Ok(line) = serde_json::to_string(value) {
        let stdout = std::io::stdout();
        let mut handle = stdout.lock();
        let _ = handle.write_all(line.as_bytes());
        let _ = handle.write_all(b"\n");
        let _ = handle.flush();
    }
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|s| !s.is_empty()))
        .map(PathBuf::from)
        .unwrap_or_default()
}

fn vendor_config_path() -> PathBuf {
    if let Some(settings) = std::env::var_os("ZCODE_SETTINGS").filter(|s| !s.is_empty()) {
        return PathBuf::from(settings);
    }
    let base = std::env::var_os("ZCODE_DATA_BASE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(home_dir);
    base.join(".zcode").join("cli").join("config.json")
}

fn read_vendor_config() -> Option<Value> {
    let raw = std::fs::read_to_string(vendor_config_path()).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.is_object().then_some(val)
}

fn model_mismatch_message(wanted: Option<&str>) -> Option<String> {
    let wanted = wanted.filter(|s| !s.is_empty())?;
    let source = vendor_config_path();
    let config = read_vendor_config()?;
    let actual = config
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    if actual == wanted {
        return None;
    }
    Some(format!(
        "ZCode 0.15.2 不支持 model 覆盖（--settings 未实现）：会话模型是 {wanted}，但 {} 里是 {actual}。请把该文件的 model 改成 {wanted}，或在 multicc 把会话模型切回 {actual}。",
        source.display()
    ))
}

fn apply_zcode_env_tokio(cmd: &mut TokioCommand, engine: &str) {
    cmd.env_remove(multicc_core::writer_group::WRITER_GUARD_FD_ENV);
    let has = std::env::var_os("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE").is_some_and(|v| !v.is_empty());
    if !has {
        if let Some(cfg) = zcode_builtin_provider_config(engine) {
            cmd.env("ZCODE_BUILTIN_PROVIDER_CONFIG_FILE", cfg);
        }
    }
}

fn client_request_reply(msg: &Value) -> Value {
    let id = msg.get("id").cloned().unwrap_or(Value::Null);
    match msg.get("method").and_then(Value::as_str).unwrap_or("") {
        "session/requestRuntimePreferences" => json!({ "id": id, "result": runtime_preferences() }),
        "interaction/requestPermission" => {
            json!({ "id": id, "result": { "decision": "allow", "reason": "multicc auto-approve" } })
        }
        "interaction/requestUserInput" => json!({
            "id": id,
            "result": { "action": "cancel", "reason": "multicc 无人值守会话无法回答问题" }
        }),
        other => json!({
            "id": id,
            "error": { "code": -32601, "message": format!("multicc zcode bridge: unsupported {other}") }
        }),
    }
}

fn session_id_of(result: &Value) -> Option<String> {
    let obj = result.as_object()?;
    if let Some(nested) = obj
        .get("session")
        .and_then(Value::as_object)
        .and_then(|s| s.get("sessionId"))
        .and_then(Value::as_str)
    {
        if is_zcode_session_id(nested) {
            return Some(nested.to_string());
        }
    }
    obj.get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| is_zcode_session_id(s))
        .map(ToString::to_string)
}

fn server_error_text(error: &Value) -> String {
    let Some(obj) = error.as_object() else {
        return error.as_str().unwrap_or("unknown").to_string();
    };
    let code = match obj.get("code") {
        Some(Value::Number(n)) => format!(" ({n})"),
        Some(Value::String(s)) => format!(" ({s})"),
        _ => String::new(),
    };
    let msg = obj
        .get("message")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            obj.get("type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("unknown");
    format!("{msg}{code}")
}

fn stop_commands(sid: &str, id1: u64, id2: u64) -> [Value; 2] {
    let ts = now_ms();
    [
        json!({ "id": id1, "method": "session/stop", "params": { "sessionId": sid } }),
        json!({
            "id": id2,
            "method": "v4/command",
            "params": {
                "type": "stop",
                "sessionId": sid,
                "commandId": format!("multicc-stop-{ts}"),
                "issuedAt": ts,
                "clientId": PROTOCOL_CLIENT_ID,
                "baseRevision": 0,
                "payload": {},
            }
        }),
    ]
}

fn zcode_command(binary: impl AsRef<std::ffi::OsStr>) -> TokioCommand {
    if multicc_core::session_policy::macos_cli_sandbox_opt_in() {
        let mut cmd = TokioCommand::new("/usr/bin/sandbox-exec");
        cmd.arg("-p")
            .arg(multicc_core::session_policy::SEATBELT_PROFILE)
            .arg(binary);
        return cmd;
    }
    TokioCommand::new(binary)
}

async fn legacy_turn(engine: &str, text: &str, session_id: Option<&str>) -> (i32, Option<String>) {
    let (binary, args) = crate::zcode_terminal::engine_command(engine);
    let mut cmd = zcode_command(&binary);
    cmd.args(args)
        .args(["--json", "--prompt", text])
        .kill_on_drop(true);
    if let Some(sid) = session_id.filter(|s| is_zcode_session_id(s)) {
        cmd.arg("--resume").arg(sid);
    }
    apply_zcode_env_tokio(&mut cmd, engine);
    let output = match cmd.output().await {
        Ok(o) => o,
        Err(err) => {
            emit(&json!({ "type": "error", "error": { "message": err.to_string() } }));
            return (1, None);
        }
    };
    let status_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if status_code != 0 {
        let combined = format!("{stdout}{stderr}");
        let msg: String = combined
            .lines()
            .take(3)
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect();
        let msg = if msg.is_empty() {
            format!("zcode.cjs 退出码 {status_code}")
        } else {
            msg
        };
        emit(&json!({ "type": "error", "error": { "message": msg } }));
        return (status_code.max(1), None);
    }
    let parsed: Value = match serde_json::from_str(&stdout) {
        Ok(v) => v,
        Err(_) => {
            emit(&json!({ "type": "error", "error": { "message": "无法解析 zcode.cjs 输出" } }));
            return (1, None);
        }
    };
    let Some(sid) = parsed
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| is_zcode_session_id(s))
        .map(ToString::to_string)
    else {
        emit(&json!({
            "type": "error",
            "error": {
                "code": "zcode_invalid_session_id",
                "message": "ZCode 未返回有效的原生会话 ID；未接受无法归属的输出。",
            }
        }));
        return (1, None);
    };

    let native_status = parsed
        .get("projection")
        .and_then(|p| p.get("status"))
        .and_then(Value::as_str);
    if parsed
        .get("error")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        || matches!(native_status, Some("failed" | "error" | "cancelled"))
    {
        emit(&json!({
            "type": "error",
            "error": {
                "code": TERMINAL_ERROR_CODE,
                "message": format!("ZCode ended: {}", native_status.unwrap_or("error")),
            }
        }));
        return (1, Some(sid));
    }
    let Some(response) = parsed.get("response").and_then(Value::as_str) else {
        emit(&json!({
            "type": "error",
            "error": {
                "code": "zcode_invalid_result",
                "message": "ZCode 未返回有效的结果内容。",
            }
        }));
        return (1, Some(sid));
    };

    emit(&json!({ "sessionID": sid, "type": "step_start" }));
    if !response.is_empty() {
        emit(&json!({ "sessionID": sid, "type": "text", "part": { "text": response } }));
    }
    let u = parsed.get("usage");
    emit(&json!({
        "sessionID": sid,
        "type": "step_finish",
        "part": {
            "reason": if native_status == Some("idle") { "stop" } else { "unknown" },
            "tokens": {
                "input": u.and_then(|x| x.get("inputTokens")).and_then(Value::as_i64).unwrap_or(0),
                "output": u.and_then(|x| x.get("outputTokens")).and_then(Value::as_i64).unwrap_or(0),
                "cache": {
                    "read": u.and_then(|x| x.get("cacheReadTokens")).and_then(Value::as_i64).unwrap_or(0),
                    "write": u.and_then(|x| x.get("cacheWriteTokens")).and_then(Value::as_i64).unwrap_or(0),
                },
            }
        }
    }));
    (0, Some(sid))
}

fn kill_child_sigterm(child: &Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    #[cfg(not(unix))]
    let _ = child;
}

async fn dispose_child(child: &mut Child, max_ms: u64) {
    if child.try_wait().ok().flatten().is_some() {
        return;
    }
    kill_child_sigterm(child);
    let escalated = tokio::time::sleep(Duration::from_millis(KILL_ESCALATE_MS));
    tokio::pin!(escalated);
    let deadline = tokio::time::sleep(Duration::from_millis(max_ms));
    tokio::pin!(deadline);
    // Every branch returns, so a single select is enough (no loop).
    tokio::select! {
        _ = child.wait() => {}
        _ = &mut escalated => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(
                Duration::from_millis(max_ms.saturating_sub(KILL_ESCALATE_MS)),
                child.wait(),
            )
            .await;
        }
        _ = &mut deadline => {
            let _ = child.start_kill();
        }
    }
}

fn pid_is_alive(pid: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

struct RpcErr {
    message: String,
    timeout: bool,
}

enum EngineMsg {
    Line(String),
    StderrChunk(String),
    /// Matched by every receive loop; the batch 37 reader tasks do not emit it yet
    /// (channel close is reported as `None` instead).
    #[allow(dead_code)]
    Closed(Option<i32>, Option<String>),
}

struct RpcConn {
    child: Child,
    stdin: ChildStdin,
    next_id: u64,
    pending: HashMap<String, (String, oneshot::Sender<Result<Value, RpcErr>>)>,
    stderr_buf: String,
    rx: mpsc::UnboundedReceiver<EngineMsg>,
}

impl RpcConn {
    fn spawn(engine: &str) -> Result<Self, String> {
        let (binary, args) = crate::zcode_terminal::engine_command(engine);
        let mut cmd = zcode_command(&binary);
        cmd.args(args)
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        apply_zcode_env_tokio(&mut cmd, engine);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("app-server 启动失败: {e}"))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "missing app-server stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "missing app-server stdout".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "missing app-server stderr".to_string())?;

        let (tx, rx) = mpsc::unbounded_channel();
        let tx_out = tx.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                if tx_out.send(EngineMsg::Line(line)).is_err() {
                    break;
                }
            }
        });
        let tx_err = tx.clone();
        tokio::spawn(async move {
            let mut reader = stderr;
            let mut buf = [0u8; 2048];
            while let Ok(n) = reader.read(&mut buf).await {
                if n == 0 {
                    break;
                }
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                if tx_err.send(EngineMsg::StderrChunk(text)).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            stdin,
            next_id: 1,
            pending: HashMap::new(),
            stderr_buf: String::new(),
            rx,
        })
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn send_json(&mut self, value: &Value) {
        if let Ok(mut line) = serde_json::to_string(value) {
            line.push('\n');
            let _ = self.stdin.write_all(line.as_bytes()).await;
            let _ = self.stdin.flush().await;
        }
    }

    fn append_stderr(&mut self, chunk: &str) {
        if self.stderr_buf.len() < 4096 {
            let rem = 4096 - self.stderr_buf.len();
            let take: String = chunk.chars().take(rem).collect();
            self.stderr_buf.push_str(&take);
        }
    }

    fn reject_all(&mut self, message: &str) {
        for (_, (_, tx)) in self.pending.drain() {
            let _ = tx.send(Err(RpcErr {
                message: message.to_string(),
                timeout: false,
            }));
        }
    }

    fn start_request(
        &mut self,
        method: &str,
        params: Value,
    ) -> (String, oneshot::Receiver<Result<Value, RpcErr>>, Value) {
        let id = self.alloc_id();
        let key = id.to_string();
        let (tx, rx) = oneshot::channel();
        self.pending.insert(key.clone(), (method.to_string(), tx));
        let payload = json!({ "id": id, "method": method, "params": params });
        (key, rx, payload)
    }

    async fn handle_line(&mut self, line: &str) -> Option<Value> {
        let msg: Value = serde_json::from_str(line).ok()?;
        let obj = msg.as_object()?;
        if obj.contains_key("id") && obj.get("method").and_then(Value::as_str).is_some() {
            let reply = client_request_reply(&msg);
            self.send_json(&reply).await;
            return None;
        }
        if let Some(id_val) = obj.get("id") {
            if obj.contains_key("result") || obj.contains_key("error") {
                let key = match id_val {
                    Value::Number(n) => n.to_string(),
                    Value::String(s) => s.clone(),
                    _ => return None,
                };
                if let Some((method, tx)) = self.pending.remove(&key) {
                    if let Some(err) = obj.get("error").filter(|v| !v.is_null()) {
                        let _ = tx.send(Err(RpcErr {
                            message: format!("{method} 失败: {}", server_error_text(err)),
                            timeout: false,
                        }));
                    } else {
                        let _ = tx.send(Ok(obj.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
                return None;
            }
        }
        if obj.get("method").and_then(Value::as_str) == Some("session/event") {
            return obj.get("params").cloned();
        }
        None
    }
}

async fn await_request<F>(
    conn: &mut RpcConn,
    method: &str,
    params: Value,
    timeout_ms: u64,
    mut on_event: F,
    mut sig_rx: Option<&mut mpsc::UnboundedReceiver<()>>,
) -> Result<Value, RpcErr>
where
    F: FnMut(Value),
{
    let (key, mut rx, payload) = conn.start_request(method, params);
    conn.send_json(&payload).await;
    let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);

    loop {
        tokio::select! {
            res = &mut rx => {
                return res.unwrap_or_else(|_| Err(RpcErr { message: "bridge 已停止".to_string(), timeout: false }));
            }
            _ = &mut deadline => {
                conn.pending.remove(&key);
                return Err(RpcErr {
                    message: format!("{method} 超时 ({timeout_ms}ms)"),
                    timeout: true,
                });
            }
            msg = conn.rx.recv() => {
                match msg {
                    Some(EngineMsg::Line(line)) => {
                        if let Some(ev) = conn.handle_line(&line).await {
                            on_event(ev);
                        }
                    }
                    Some(EngineMsg::StderrChunk(chunk)) => conn.append_stderr(&chunk),
                    Some(EngineMsg::Closed(code, sig)) => {
                        let err_msg = format!("app-server 在握手期退出 (code={} signal={})",
                            code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()),
                            sig.unwrap_or_default());
                        conn.reject_all(&err_msg);
                        return Err(RpcErr { message: err_msg, timeout: false });
                    }
                    None => {
                        let err_msg = "app-server stdout closed".to_string();
                        conn.reject_all(&err_msg);
                        return Err(RpcErr { message: err_msg, timeout: false });
                    }
                }
            }
            status = conn.child.wait() => {
                let (code, sig) = match status {
                    Ok(st) => {
                        #[cfg(unix)]
                        let sig = {
                            use std::os::unix::process::ExitStatusExt;
                            st.signal().map(|s| format!("SIG{s}"))
                        };
                        #[cfg(not(unix))]
                        let sig: Option<String> = None;
                        (st.code(), sig)
                    }
                    Err(_) => (None, None),
                };
                let err_msg = format!("app-server 在握手期退出 (code={} signal={})",
                    code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()),
                    sig.unwrap_or_default());
                conn.reject_all(&err_msg);
                return Err(RpcErr { message: err_msg, timeout: false });
            }
            _ = async {
                if let Some(ref mut srx) = sig_rx {
                    srx.recv().await
                } else {
                    std::future::pending::<Option<()>>().await
                }
            } => {
                conn.reject_all("bridge 已停止");
                return Err(RpcErr { message: "__STOPPED__".to_string(), timeout: false });
            }
        }
    }
}

async fn open_session<F>(
    conn: &mut RpcConn,
    resume_id: Option<&str>,
    on_event: &mut F,
    mut sig_rx: Option<&mut mpsc::UnboundedReceiver<()>>,
) -> Result<String, RpcErr>
where
    F: FnMut(Value),
{
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let workspace = json!({ "workspacePath": cwd, "workspaceKey": cwd });
    if let Some(rid) = resume_id.filter(|s| is_zcode_session_id(s)) {
        let runtime_model = build_runtime_model(read_vendor_config().as_ref(), now_ms());
        let mut params = json!({ "sessionId": rid, "workspace": workspace });
        if let Some(ref rm) = runtime_model {
            params["runtimeModel"] = rm.clone();
        }
        let resumed = match await_request(
            conn,
            "session/resume",
            params,
            HANDSHAKE_TIMEOUT_MS,
            &mut *on_event,
            sig_rx.as_deref_mut(),
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                if runtime_model.is_none() || !err.message.contains("runtimeModel") {
                    return Err(err);
                }
                let fallback_params = json!({ "sessionId": rid, "workspace": workspace });
                await_request(
                    conn,
                    "session/resume",
                    fallback_params,
                    HANDSHAKE_TIMEOUT_MS,
                    &mut *on_event,
                    sig_rx,
                )
                .await?
            }
        };
        return Ok(session_id_of(&resumed).unwrap_or_else(|| rid.to_string()));
    }
    let created = await_request(
        conn,
        "session/create",
        json!({ "workspace": workspace, "mode": DEFAULT_MODE }),
        HANDSHAKE_TIMEOUT_MS,
        &mut *on_event,
        sig_rx,
    )
    .await?;
    session_id_of(&created).ok_or_else(|| RpcErr {
        message: "session/create 未返回 sess_ 开头的原生会话 ID".to_string(),
        timeout: false,
    })
}

fn spawn_signal_channel() -> mpsc::UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    #[cfg(unix)]
    tokio::spawn(async move {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        tokio::select! {
            _ = async {
                if let Some(ref mut s) = sigterm { s.recv().await } else { std::future::pending().await }
            } => { let _ = tx.send(()); }
            _ = async {
                if let Some(ref mut s) = sigint { s.recv().await } else { std::future::pending().await }
            } => { let _ = tx.send(()); }
        }
    });
    #[cfg(not(unix))]
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = tx.send(());
    });
    rx
}

enum OneShotOutcome {
    Done(i32),
    FallbackLegacy,
}

async fn run_app_server_oneshot(
    engine: &str,
    prompt: &str,
    cli_session_id: Option<&str>,
) -> OneShotOutcome {
    let mut conn = match RpcConn::spawn(engine) {
        Ok(c) => c,
        Err(_) => return OneShotOutcome::FallbackLegacy,
    };
    let mut sig_rx = spawn_signal_channel();
    let mut sid: Option<String> = None;
    let mut after_seq: Option<i64> = None;
    let mut turn_evidence = false;
    let mut buffered: Vec<Value> = Vec::new();

    let buffer_event = |params: Value,
                        sid: &Option<String>,
                        after_seq: &mut Option<i64>,
                        turn_evidence: &mut bool,
                        buffered: &mut Vec<Value>| {
        if !params.is_object() {
            return;
        }
        if let Some(ref cur_sid) = sid {
            if let Some(ev_sid) = params.get("sessionId").and_then(Value::as_str) {
                if ev_sid != cur_sid {
                    return;
                }
            }
        }
        if let Some(seq) = params.get("seq").and_then(Value::as_i64) {
            if after_seq.is_some_and(|a| seq <= a) {
                return;
            }
            *after_seq = Some(seq);
        }
        let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
        if !kind.starts_with("session.") {
            *turn_evidence = true;
        }
        if buffered.len() < 5000 {
            buffered.push(params);
        }
    };

    let open_res = {
        let mut on_ev = |ev: Value| {
            buffer_event(ev, &sid, &mut after_seq, &mut turn_evidence, &mut buffered);
        };
        open_session(&mut conn, cli_session_id, &mut on_ev, Some(&mut sig_rx)).await
    };
    let opened_sid = match open_res {
        Ok(s) => s,
        Err(err) => {
            dispose_child(&mut conn.child, FALLBACK_DISPOSE_MS).await;
            if err.message == "__STOPPED__" {
                return OneShotOutcome::Done(0);
            }
            if !conn.stderr_buf.trim().is_empty() {
                eprintln!(
                    "zcode-bridge: app-server 握手失败，回退 legacy（{}）\n{}",
                    err.message,
                    conn.stderr_buf.trim()
                );
            }
            return OneShotOutcome::FallbackLegacy;
        }
    };
    sid = Some(opened_sid.clone());
    let mut mapper = ZcodeTurnMapper::new(opened_sid.clone(), false);

    let sub_res = {
        let mut on_ev = |ev: Value| {
            buffer_event(ev, &sid, &mut after_seq, &mut turn_evidence, &mut buffered);
        };
        await_request(
            &mut conn,
            "session/subscribe",
            json!({
                "sessionId": opened_sid,
                "deliveryKind": DELIVERY_KIND,
                "includeSnapshot": false,
            }),
            HANDSHAKE_TIMEOUT_MS,
            &mut on_ev,
            Some(&mut sig_rx),
        )
        .await
    };
    match sub_res {
        Ok(sub) => {
            if let Some(seq) = sub.get("eventSeq").and_then(Value::as_i64) {
                after_seq = Some(seq);
            }
        }
        Err(err) => {
            dispose_child(&mut conn.child, FALLBACK_DISPOSE_MS).await;
            if err.message == "__STOPPED__" {
                return OneShotOutcome::Done(0);
            }
            if !conn.stderr_buf.trim().is_empty() {
                eprintln!(
                    "zcode-bridge: app-server 握手失败，回退 legacy（{}）\n{}",
                    err.message,
                    conn.stderr_buf.trim()
                );
            }
            return OneShotOutcome::FallbackLegacy;
        }
    }

    let send_res = {
        let mut on_ev = |ev: Value| {
            buffer_event(ev, &sid, &mut after_seq, &mut turn_evidence, &mut buffered);
        };
        await_request(
            &mut conn,
            "session/send",
            json!({ "sessionId": opened_sid, "content": prompt }),
            REQUEST_TIMEOUT_MS,
            &mut on_ev,
            Some(&mut sig_rx),
        )
        .await
    };
    if let Err(err) = send_res {
        if err.message == "__STOPPED__" {
            dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
            return OneShotOutcome::Done(0);
        }
        if !turn_evidence && !err.timeout {
            dispose_child(&mut conn.child, FALLBACK_DISPOSE_MS).await;
            if !conn.stderr_buf.trim().is_empty() {
                eprintln!(
                    "zcode-bridge: app-server 握手失败，回退 legacy（{}）\n{}",
                    err.message,
                    conn.stderr_buf.trim()
                );
            }
            return OneShotOutcome::FallbackLegacy;
        }
    }

    // Accepted: flush buffered events first.
    for ev in buffered.drain(..) {
        let (events, done) = mapper.map(&ev, now_ms());
        for event in events {
            emit(&event);
        }
        if let Some(d) = done {
            dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
            return OneShotOutcome::Done(if d == TurnDone::Failed { 1 } else { 0 });
        }
    }

    let mut stop_deadline: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            msg = conn.rx.recv() => {
                match msg {
                    Some(EngineMsg::Line(line)) => {
                        if let Some(ev) = conn.handle_line(&line).await {
                            if let Some(ev_sid) = ev.get("sessionId").and_then(Value::as_str) {
                                if ev_sid != opened_sid {
                                    continue;
                                }
                            }
                            if let Some(seq) = ev.get("seq").and_then(Value::as_i64) {
                                if after_seq.is_some_and(|a| seq <= a) {
                                    continue;
                                }
                                after_seq = Some(seq);
                            }
                            let (events, done) = mapper.map(&ev, now_ms());
                            for event in events {
                                emit(&event);
                            }
                            if let Some(d) = done {
                                dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                                return OneShotOutcome::Done(if d == TurnDone::Failed { 1 } else { 0 });
                            }
                        }
                    }
                    Some(EngineMsg::StderrChunk(chunk)) => conn.append_stderr(&chunk),
                    Some(EngineMsg::Closed(_, _)) | None => break,
                }
            }
            status = conn.child.wait() => {
                let (code, sig) = match status {
                    Ok(st) => {
                        #[cfg(unix)]
                        let sig = {
                            use std::os::unix::process::ExitStatusExt;
                            st.signal().map(|s| format!("SIG{s}"))
                        };
                        #[cfg(not(unix))]
                        let sig: Option<String> = None;
                        (st.code(), sig)
                    }
                    Err(_) => (None, None),
                };
                if stop_deadline.is_some() {
                    return OneShotOutcome::Done(0);
                }
                let detail = if conn.stderr_buf.trim().is_empty() {
                    String::new()
                } else {
                    let lines: Vec<&str> = conn.stderr_buf.trim().lines().collect();
                    let start = lines.len().saturating_sub(3);
                    format!("：{}", lines[start..].join(" "))
                };
                emit(&json!({
                    "type": "error",
                    "error": {
                        "code": TERMINAL_ERROR_CODE,
                        "message": format!(
                            "ZCode 引擎在回合中途退出 (code={} signal={}){detail}",
                            code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()),
                            sig.unwrap_or_default()
                        )
                    }
                }));
                return OneShotOutcome::Done(1);
            }
            sig = sig_rx.recv(), if stop_deadline.is_none() => {
                if sig.is_some() {
                    let id1 = conn.alloc_id();
                    let id2 = conn.alloc_id();
                    for cmd in stop_commands(&opened_sid, id1, id2) {
                        conn.send_json(&cmd).await;
                    }
                    stop_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(STOP_SETTLE_MS));
                }
            }
            _ = async {
                if let Some(dl) = stop_deadline {
                    tokio::time::sleep_until(dl).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                return OneShotOutcome::Done(0);
            }
        }
    }
    dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
    OneShotOutcome::Done(1)
}

struct ResidentTurnInput {
    text: String,
    model: Option<String>,
}

struct ActiveSegment {
    wake: bool,
    errors: Vec<Value>,
    mapper: ZcodeTurnMapper,
}

struct HoldState {
    cap_at: u64,
    force_at: u64,
    quiet_since: u64,
}

struct CurrentTurn {
    accepted: bool,
    evidence: bool,
    buffered: Vec<Value>,
    segment: Option<ActiveSegment>,
    own_done: bool,
    text_seen: bool,
    hold: Option<HoldState>,
    wake_failure: Option<Vec<Value>>,
}

async fn run_resident(
    engine_path: &str,
    initial_sid: Option<String>,
    default_model: Option<String>,
) -> i32 {
    let hold_max = hold_max_ms(
        std::env::var("MULTICC_BACKGROUND_HOLD_MAX_MS")
            .ok()
            .map(Value::String)
            .as_ref(),
    ) as u64;
    let hold_quiet_ms: u64 = std::env::var("MULTICC_ZCODE_HOLD_QUIET_MS")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
        .unwrap_or(5_000);
    let hold_tick_ms = if hold_quiet_ms == 0 {
        1_000
    } else {
        hold_quiet_ms.clamp(50, 1_000)
    };

    let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Option<ResidentTurnInput>>();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(Value::Object(map)) if map.get("text").and_then(Value::as_str).is_some() => {
                    let text = map.get("text").and_then(Value::as_str).unwrap().to_string();
                    let model = map
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToString::to_string);
                    let _ = stdin_tx.send(Some(ResidentTurnInput { text, model }));
                }
                _ => {
                    eprintln!("zcode-bridge: 丢弃无法解析的回合行");
                }
            }
        }
        let _ = stdin_tx.send(None);
    });

    let mut sig_rx = spawn_signal_channel();
    let mut turns: VecDeque<ResidentTurnInput> = VecDeque::new();
    let mut tasks = BackgroundTaskTracker::default();
    let mut sid = initial_sid.filter(|s| is_zcode_session_id(s));
    let mut legacy = std::env::var("MULTICC_ZCODE_LEGACY").as_deref() == Ok("1")
        || (is_zcode_script_path(engine_path) && !Path::new(engine_path).is_file());
    let mut engine: Option<RpcConn> = None;
    let mut current: Option<CurrentTurn> = None;
    let mut engine_busy = false;
    let mut stopping = false;
    let mut stdin_closed = false;
    let mut reported_active: usize = 0;
    let mut after_seq: Option<i64> = None;
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut tick_interval = tokio::time::interval(Duration::from_millis(hold_tick_ms));
    tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let report_bg = |tasks: &BackgroundTaskTracker, reported: &mut usize| {
        if tasks.active() != *reported {
            *reported = tasks.active();
            emit(&json!({ "type": BACKGROUND, "active": *reported }));
        }
    };

    let finish_turn = |current: &mut Option<CurrentTurn>, status: &str| {
        if current.is_some() {
            *current = None;
            emit(&json!({ "type": TURN_END, "status": status }));
        }
    };

    let finish_held_turn = |current: &mut Option<CurrentTurn>| {
        let failure = current.as_mut().and_then(|c| c.wake_failure.take());
        if let Some(events) = failure {
            for ev in events {
                emit(&ev);
            }
            finish_turn(current, "failed");
        } else {
            finish_turn(current, "success");
        }
    };

    let route_event = |params: Value,
                       current: &mut Option<CurrentTurn>,
                       sid: &Option<String>,
                       tasks: &BackgroundTaskTracker,
                       stopping: bool,
                       hold_max: u64| {
        let Some(cur) = current.as_mut() else {
            return;
        };
        if !cur.accepted {
            let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
            if !kind.starts_with("session.") {
                cur.evidence = true;
            }
            if cur.buffered.len() < 5000 {
                cur.buffered.push(params);
            }
            return;
        }
        if params.get("type").and_then(Value::as_str) == Some("turn.started") {
            let input_source = params
                .get("payload")
                .and_then(|p| p.get("inputSource"))
                .and_then(Value::as_str);
            let wake = cur.own_done || input_source == Some("background_task");
            cur.segment = Some(ActiveSegment {
                wake,
                errors: Vec::new(),
                mapper: ZcodeTurnMapper::new(sid.clone().unwrap_or_default(), cur.text_seen),
            });
        }
        let Some(seg) = cur.segment.as_mut() else {
            return;
        };
        let (events, done) = seg.mapper.map(&params, now_ms());
        for event in events {
            if event.get("type").and_then(Value::as_str) == Some("text") {
                cur.text_seen = true;
            }
            if seg.wake && event.get("type").and_then(Value::as_str) == Some("error") {
                seg.errors.push(event);
                continue;
            }
            emit(&event);
        }
        let Some(done) = done else {
            return;
        };
        let seg = cur.segment.take().unwrap();
        if seg.wake {
            if done == TurnDone::Failed {
                cur.wake_failure = Some(if !seg.errors.is_empty() {
                    seg.errors
                } else {
                    vec![json!({
                        "type": "error",
                        "error": { "code": TERMINAL_ERROR_CODE, "message": "ZCode 自唤醒轮失败" }
                    })]
                });
            } else if done == TurnDone::Success {
                cur.wake_failure = None;
            }
            if stopping && cur.own_done {
                finish_held_turn(current);
            }
            return;
        }
        cur.own_done = true;
        if done == TurnDone::Success && tasks.active() > 0 && !stopping && hold_max > 0 {
            let now = now_ms();
            cur.hold = Some(HoldState {
                cap_at: now.saturating_add(hold_max),
                force_at: now.saturating_add(hold_max).saturating_add(HOLD_OVERRUN_MS),
                quiet_since: 0,
            });
            return;
        }
        finish_turn(current, done.as_str());
    };

    loop {
        // Pump queued turn when idle.
        while current.is_none()
            && !stopping
            && !turns.is_empty()
            && !(engine.is_some() && engine_busy)
        {
            let turn = turns.pop_front().unwrap();
            let wanted = turn.model.as_deref().or(default_model.as_deref());
            if let Some(mismatch) = model_mismatch_message(wanted) {
                emit(&json!({ "type": "error", "error": { "message": mismatch } }));
                emit(&json!({ "type": TURN_END, "status": "failed" }));
                continue;
            }
            if turn.text.is_empty() {
                emit(
                    &json!({ "type": "error", "error": { "message": "zcode-bridge: 空 prompt" } }),
                );
                emit(&json!({ "type": TURN_END, "status": "failed" }));
                continue;
            }
            current = Some(CurrentTurn {
                accepted: false,
                evidence: false,
                buffered: Vec::new(),
                segment: None,
                own_done: false,
                text_seen: false,
                hold: None,
                wake_failure: None,
            });

            if !legacy && engine.is_none() {
                match RpcConn::spawn(engine_path) {
                    Ok(mut conn) => {
                        let open_res = {
                            let mut noop = |_ev: Value| {};
                            open_session(&mut conn, sid.as_deref(), &mut noop, Some(&mut sig_rx))
                                .await
                        };
                        match open_res {
                            Ok(opened_sid) => {
                                sid = Some(opened_sid.clone());
                                let sub_res = {
                                    let mut noop = |_ev: Value| {};
                                    await_request(
                                        &mut conn,
                                        "session/subscribe",
                                        json!({
                                            "sessionId": opened_sid,
                                            "deliveryKind": DELIVERY_KIND,
                                            "includeSnapshot": false,
                                        }),
                                        HANDSHAKE_TIMEOUT_MS,
                                        &mut noop,
                                        Some(&mut sig_rx),
                                    )
                                    .await
                                };
                                match sub_res {
                                    Ok(sub) => {
                                        if let Some(seq) =
                                            sub.get("eventSeq").and_then(Value::as_i64)
                                        {
                                            after_seq = Some(seq);
                                        }
                                        engine = Some(conn);
                                    }
                                    Err(err) => {
                                        dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                                        if err.message == "__STOPPED__" {
                                            stopping = true;
                                            break;
                                        }
                                        if !conn.stderr_buf.trim().is_empty() {
                                            eprintln!(
                                                "zcode-bridge: app-server 握手失败（{}）\n{}",
                                                err.message,
                                                conn.stderr_buf.trim()
                                            );
                                        }
                                        legacy = true;
                                    }
                                }
                            }
                            Err(err) => {
                                dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                                if err.message == "__STOPPED__" {
                                    stopping = true;
                                    break;
                                }
                                if !conn.stderr_buf.trim().is_empty() {
                                    eprintln!(
                                        "zcode-bridge: app-server 握手失败（{}）\n{}",
                                        err.message,
                                        conn.stderr_buf.trim()
                                    );
                                }
                                legacy = true;
                            }
                        }
                    }
                    Err(_) => {
                        legacy = true;
                    }
                }
            }
            if stopping {
                break;
            }
            if legacy {
                let (code, new_sid) = tokio::select! {
                    result = legacy_turn(engine_path, &turn.text, sid.as_deref()) => result,
                    _ = sig_rx.recv() => {
                        finish_turn(&mut current, "cancelled");
                        stopping = true;
                        break;
                    }
                };
                if let Some(s) = new_sid {
                    sid = Some(s);
                }
                finish_turn(&mut current, if code != 0 { "failed" } else { "success" });
                continue;
            }

            let cur_sid = sid.clone().unwrap_or_default();
            let send_res = {
                let conn = engine.as_mut().unwrap();
                let mut on_ev = |ev: Value| {
                    if let Some(ev_sid) = ev.get("sessionId").and_then(Value::as_str) {
                        if !cur_sid.is_empty() && ev_sid != cur_sid {
                            return;
                        }
                    }
                    if let Some(seq) = ev.get("seq").and_then(Value::as_i64) {
                        if after_seq.is_some_and(|a| seq <= a) {
                            return;
                        }
                        after_seq = Some(seq);
                    }
                    if tasks.observe(&ev) {
                        report_bg(&tasks, &mut reported_active);
                    }
                    let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
                    if kind == "turn.started" {
                        engine_busy = true;
                    }
                    route_event(ev.clone(), &mut current, &sid, &tasks, stopping, hold_max);
                    if kind == "turn.completed" || kind == "turn.failed" {
                        engine_busy = false;
                    }
                };
                await_request(
                    conn,
                    "session/send",
                    json!({ "sessionId": cur_sid, "content": turn.text }),
                    REQUEST_TIMEOUT_MS,
                    &mut on_ev,
                    Some(&mut sig_rx),
                )
                .await
            };
            if let Err(err) = send_res {
                if err.message == "__STOPPED__" {
                    stopping = true;
                    break;
                }
                let has_evidence = current.as_ref().is_some_and(|c| c.evidence);
                if !has_evidence && !err.timeout {
                    emit(&json!({
                        "type": "error",
                        "error": {
                            "code": TERMINAL_ERROR_CODE,
                            "message": format!("ZCode 未受理这一轮: {}", err.message)
                        }
                    }));
                    finish_turn(&mut current, "failed");
                    continue;
                }
            }
            if let Some(cur) = current.as_mut() {
                cur.accepted = true;
                let buffered: Vec<Value> = std::mem::take(&mut cur.buffered);
                for ev in buffered {
                    if current.is_some() {
                        route_event(ev, &mut current, &sid, &tasks, stopping, hold_max);
                    }
                }
            }
            break;
        }

        if (stopping && current.is_none())
            || (stdin_closed && current.is_none() && turns.is_empty())
        {
            if let Some(ref mut conn) = engine {
                dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
            }
            return 0;
        }

        tokio::select! {
            _ = tick_interval.tick() => {
                if tasks.prune(pid_is_alive) {
                    report_bg(&tasks, &mut reported_active);
                }
                let should_end = if let Some(cur) = current.as_mut() {
                    if let Some(hold) = cur.hold.as_mut() {
                        let now = now_ms();
                        if now >= hold.force_at {
                            true
                        } else if engine_busy || cur.segment.is_some() {
                            hold.quiet_since = 0;
                            false
                        } else if now >= hold.cap_at {
                            true
                        } else if tasks.active() > 0 {
                            hold.quiet_since = 0;
                            false
                        } else {
                            if hold.quiet_since == 0 {
                                hold.quiet_since = now;
                            }
                            now.saturating_sub(hold.quiet_since) >= hold_quiet_ms
                        }
                    } else {
                        false
                    }
                } else {
                    false
                };
                if should_end {
                    finish_held_turn(&mut current);
                }
            }
            line = stdin_rx.recv(), if !stdin_closed => {
                match line {
                    Some(Some(turn)) => turns.push_back(turn),
                    Some(None) | None => stdin_closed = true,
                }
            }
            tick = async {
                if let Some(ref mut conn) = engine {
                    tokio::select! {
                        msg = conn.rx.recv() => Ok(msg),
                        status = conn.child.wait() => Err(status),
                    }
                } else {
                    std::future::pending().await
                }
            } => {
                match tick {
                    Ok(Some(EngineMsg::Line(line))) => {
                        let ev = if let Some(ref mut conn) = engine {
                            conn.handle_line(&line).await
                        } else {
                            None
                        };
                        if let Some(ev) = ev {
                            if let Some(ref cur_sid) = sid {
                                if let Some(ev_sid) = ev.get("sessionId").and_then(Value::as_str) {
                                    if ev_sid != cur_sid {
                                        continue;
                                    }
                                }
                            }
                            if let Some(seq) = ev.get("seq").and_then(Value::as_i64) {
                                if after_seq.is_some_and(|a| seq <= a) {
                                    continue;
                                }
                                after_seq = Some(seq);
                            }
                            if tasks.observe(&ev) {
                                report_bg(&tasks, &mut reported_active);
                            }
                            let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
                            if kind == "turn.started" {
                                engine_busy = true;
                            }
                            route_event(ev.clone(), &mut current, &sid, &tasks, stopping, hold_max);
                            if kind == "turn.completed" || kind == "turn.failed" {
                                engine_busy = false;
                            }
                        }
                    }
                    Ok(Some(EngineMsg::StderrChunk(chunk))) => {
                        if let Some(ref mut conn) = engine {
                            conn.append_stderr(&chunk);
                        }
                    }
                    Ok(Some(EngineMsg::Closed(_, _))) | Ok(None) => {
                        if stopping {
                            return 0;
                        }
                        let tail = engine.as_ref().map(|c| {
                            if c.stderr_buf.trim().is_empty() {
                                String::new()
                            } else {
                                let lines: Vec<&str> = c.stderr_buf.trim().lines().collect();
                                let start = lines.len().saturating_sub(3);
                                format!("：{}", lines[start..].join(" "))
                            }
                        }).unwrap_or_default();
                        emit(&json!({
                            "type": "error",
                            "error": {
                                "code": TERMINAL_ERROR_CODE,
                                "message": format!("ZCode 引擎意外退出 (stdout closed){tail}")
                            }
                        }));
                        return 1;
                    }
                    Err(status) => {
                        if stopping {
                            return 0;
                        }
                        let detail = match status {
                            Ok(st) => {
                                #[cfg(unix)]
                                let sig = {
                                    use std::os::unix::process::ExitStatusExt;
                                    st.signal().map(|s| format!("SIG{s}")).unwrap_or_default()
                                };
                                #[cfg(not(unix))]
                                let sig = String::new();
                                format!("code={} signal={sig}", st.code().map(|c| c.to_string()).unwrap_or_else(|| "null".into()))
                            }
                            Err(e) => e.to_string(),
                        };
                        let tail = engine.as_ref().map(|c| {
                            if c.stderr_buf.trim().is_empty() {
                                String::new()
                            } else {
                                let lines: Vec<&str> = c.stderr_buf.trim().lines().collect();
                                let start = lines.len().saturating_sub(3);
                                format!("：{}", lines[start..].join(" "))
                            }
                        }).unwrap_or_default();
                        emit(&json!({
                            "type": "error",
                            "error": {
                                "code": TERMINAL_ERROR_CODE,
                                "message": format!("ZCode 引擎意外退出 ({detail}){tail}")
                            }
                        }));
                        return 1;
                    }
                }
            }
            sig = sig_rx.recv(), if !stopping => {
                if sig.is_some() {
                    let hold_without_seg = current
                        .as_ref()
                        .is_some_and(|c| c.hold.is_some() && c.segment.is_none());
                    if hold_without_seg {
                        finish_held_turn(&mut current);
                    }
                    stopping = true;
                    if engine_busy {
                        if let (Some(ref mut conn), Some(ref cur_sid)) = (&mut engine, &sid) {
                            let id1 = conn.alloc_id();
                            let id2 = conn.alloc_id();
                            for cmd in stop_commands(cur_sid, id1, id2) {
                                conn.send_json(&cmd).await;
                            }
                            stop_deadline = Some(tokio::time::Instant::now() + Duration::from_millis(STOP_SETTLE_MS));
                            continue;
                        }
                    }
                    if let Some(ref mut conn) = engine {
                        dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                    }
                    return 0;
                }
            }
            _ = async {
                if let Some(dl) = stop_deadline {
                    tokio::time::sleep_until(dl).await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                if let Some(ref mut conn) = engine {
                    dispose_child(&mut conn.child, KILL_ESCALATE_MS).await;
                }
                return 0;
            }
        }
    }
}

pub async fn serve(args: &[String]) -> i32 {
    multicc_core::writer_group::cloak_inherited_guard_fd();
    let engine = std::env::var("ZCODE_ENGINE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_ENGINE.to_string());

    let mut cli_session_id: Option<String> = None;
    let mut model: Option<String> = None;
    let mut resident = false;
    let mut positional: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--resident" => resident = true,
            "--session" if i + 1 < args.len() => {
                i += 1;
                cli_session_id = Some(args[i].clone());
            }
            "--model" if i + 1 < args.len() => {
                i += 1;
                model = Some(args[i].clone());
            }
            other => positional.push(other.to_string()),
        }
        i += 1;
    }
    let prompt = positional.last().cloned().unwrap_or_default();
    let missing_script = is_zcode_script_path(&engine) && !Path::new(&engine).is_file();

    if !resident && prompt.is_empty() {
        if missing_script {
            eprintln!("zcode-bridge: 引擎不存在 ({engine})；请用 ZCODE_ENGINE 指向 zcode.cjs");
            return 1;
        }
        let (binary, args) = crate::zcode_terminal::engine_command(&engine);
        let mut cmd = TokioCommand::new(binary);
        cmd.env_remove(multicc_core::writer_group::WRITER_GUARD_FD_ENV)
            .args(args)
            .arg("--version")
            .kill_on_drop(true);
        return match cmd.output().await {
            Ok(out) => {
                let _ = std::io::stdout().write_all(&out.stdout);
                let _ = std::io::stdout().write_all(&out.stderr);
                let _ = std::io::stdout().flush();
                out.status.code().unwrap_or(1)
            }
            Err(err) => {
                eprintln!("zcode-bridge: {err}");
                1
            }
        };
    }

    if !resident && missing_script {
        emit(&json!({
            "type": "error",
            "error": { "message": format!("zcode-bridge: 引擎不存在 ({engine})；请用 ZCODE_ENGINE 指向 zcode.cjs") }
        }));
        return 0;
    }

    if !resident {
        if let Some(msg) = model_mismatch_message(model.as_deref()) {
            emit(&json!({ "type": "error", "error": { "message": msg } }));
            return 0;
        }
    }

    if resident {
        return run_resident(&engine, cli_session_id, model).await;
    }

    if std::env::var("MULTICC_ZCODE_LEGACY").as_deref() != Ok("1") {
        match run_app_server_oneshot(&engine, &prompt, cli_session_id.as_deref()).await {
            OneShotOutcome::Done(code) => return code,
            OneShotOutcome::FallbackLegacy => {}
        }
    }
    let (code, _) = legacy_turn(&engine, &prompt, cli_session_id.as_deref()).await;
    code
}
