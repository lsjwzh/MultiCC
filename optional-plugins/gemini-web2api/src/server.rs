//! 本地原生服务进程管理：插件拉起包内附的 gemini-web2api 原生二进制（darwin/arm64），
//! 作为本插件进程的子进程在本机运行、处理全部业务请求（/v1/*、/admin/api/* 等都在它里面）；
//! 本插件只负责把它拉起、监督存活、转发客户端流量，并把它的输出落到 server.log。
//! 二进制来源与许可证见 THIRD_PARTY.md（上游 gemini-web2api-go，MIT）。
//!
//! token 通过环境变量注入子进程（ADMIN_TOKEN / API_KEY 仍只存在 .env 文件里），
//! 不进命令行参数，避免在 ps 里明文可见。

use crate::client;
use crate::config::{expand_tilde, Config};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SERVER_BIN_NAME: &str = "gemini-web2api";
pub const SERVER_LOG: &str = "server.log";
pub const SERVER_DB: &str = "gemini.db";

/// 子进程持有状态（挂在 supervisor::Shared 上，监督循环独占操作）。
pub struct ServerState {
    pub child: Option<Child>,
    pub pid: Option<i64>,
    pub started_at: Option<i64>,
    pub last_exit: Option<i64>,
}

impl ServerState {
    pub fn new() -> Self {
        Self { child: None, pid: None, started_at: None, last_exit: None }
    }
}

fn epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn db_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVER_DB)
}

pub fn log_path(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVER_LOG)
}

/// Keep the database, SQLite sidecar files, and server log private even when
/// the upstream binary creates them with the process umask. The directory
/// mode closes the access window before the first supervisor tick.
pub fn harden_private_files(data_dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let _ = std::fs::set_permissions(data_dir, std::fs::Permissions::from_mode(0o700));
        for path in [
            db_path(data_dir),
            data_dir.join("gemini.db-wal"),
            data_dir.join("gemini.db-shm"),
            log_path(data_dir),
        ] {
            if path.exists() {
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

/// 解析要拉起的二进制：配置里的 serverBinary 覆盖 > 与本插件二进制同目录的包内二进制
/// （bin/<os>-<arch>/gemini-web2api，与 gemini-web2api-plugin 并排）。
pub fn resolve_binary(cfg: &Config) -> PathBuf {
    let configured = cfg.server_binary.trim();
    if !configured.is_empty() {
        return PathBuf::from(expand_tilde(configured));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join(SERVER_BIN_NAME);
        }
    }
    PathBuf::from(SERVER_BIN_NAME)
}

/// 二进制版本（--version 首行）；不存在或跑不起来返回 None。
pub fn binary_version(path: &Path) -> Option<String> {
    let out = Command::new(path).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// 拉起参数（纯函数，方便单测）：数据落插件数据目录的 gemini.db，监听配置端口。
pub fn server_args(cfg: &Config, db: &Path) -> Vec<String> {
    vec![
        "--db".into(),
        db.to_string_lossy().to_string(),
        "--port".into(),
        cfg.port.to_string(),
    ]
}

/// 回收已退出的子进程；返回当前是否在跑。
fn poll(st: &mut ServerState) -> bool {
    let Some(child) = st.child.as_mut() else {
        return false;
    };
    match child.try_wait() {
        Ok(Some(status)) => {
            st.last_exit = status.code().map(|c| c as i64);
            st.child = None;
            st.pid = None;
            st.started_at = None;
            false
        }
        Ok(None) => true,
        Err(_) => false,
    }
}

fn summary_from(st: &mut ServerState, shared: &crate::supervisor::Shared, cfg: &Config) -> Value {
    harden_private_files(&shared.data_dir);
    let running = poll(st);
    let binary = resolve_binary(cfg);
    let db = db_path(&shared.data_dir);
    json!({
        "exists": binary.is_file(),
        "binary": binary.to_string_lossy().to_string(),
        "version": binary_version(&binary),
        "running": running,
        "pid": st.pid,
        "startedAt": st.started_at,
        "lastExit": st.last_exit,
        "db": db.to_string_lossy().to_string(),
        "dbExists": db.is_file(),
        "dbBytes": std::fs::metadata(&db).map(|m| m.len()).unwrap_or(0),
        "port": cfg.port,
        "baseUrl": cfg.service_base_url(),
    })
}

pub fn summary(shared: &crate::supervisor::Shared, cfg: &Config) -> Value {
    let mut st = shared.server.lock().unwrap_or_else(|p| p.into_inner());
    summary_from(&mut st, shared, cfg)
}

fn spawn_locked(
    st: &mut ServerState,
    shared: &crate::supervisor::Shared,
    cfg: &Config,
) -> Result<Value, String> {
    if poll(st) {
        return Ok(summary_from(st, shared, cfg));
    }
    let binary = resolve_binary(cfg);
    if !binary.is_file() {
        return Err(format!(
            "找不到服务二进制 {}：先运行 scripts/build.sh 构建包内二进制，或在面板设置里填「服务二进制路径」",
            binary.display()
        ));
    }
    let db = db_path(&shared.data_dir);
    if let Some(parent) = db.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建数据目录失败：{e}"))?;
    }
    harden_private_files(&shared.data_dir);
    let log_file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path(&shared.data_dir))
        .map_err(|e| format!("打开 server.log 失败：{e}"))?;
    harden_private_files(&shared.data_dir);
    let log_clone = log_file.try_clone().map_err(|e| format!("打开 server.log 失败：{e}"))?;
    let mut cmd = Command::new(&binary);
    cmd.args(server_args(cfg, &db))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_clone))
        .stderr(Stdio::from(log_file))
        .current_dir(&shared.data_dir);
    // token 走环境变量：仍只以 .env 为唯一来源，不进 argv、不落本插件配置。
    let env_map = std::fs::read_to_string(&cfg.env_file)
        .map(|text| client::parse_env_file(&text))
        .unwrap_or_default();
    for key in ["ADMIN_TOKEN", "API_KEY"] {
        if let Some(value) = env_map.get(key) {
            if !value.trim().is_empty() {
                cmd.env(key, value);
            }
        }
    }
    let mut child = cmd.spawn().map_err(|e| format!("拉起服务进程失败：{e}"))?;
    let pid = child.id() as i64;
    // 给一行启动标记方便在 server.log 里对时间（不含任何密钥）。
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = writeln!(stdin, "log");
    }
    st.pid = Some(pid);
    st.started_at = Some(epoch_secs());
    st.last_exit = None;
    st.child = Some(child);
    Ok(summary_from(st, shared, cfg))
}

/// 拉起服务进程（已在跑则原样返回摘要）。
pub fn start(shared: &crate::supervisor::Shared, cfg: &Config) -> Result<Value, String> {
    let mut st = shared.server.lock().unwrap_or_else(|p| p.into_inner());
    spawn_locked(&mut st, shared, cfg)
}

/// 确保在跑：没在跑就拉起（监督循环每轮调用；heldStop 时由调用方跳过）。
pub fn ensure_running(shared: &crate::supervisor::Shared, cfg: &Config) -> Result<Value, String> {
    start(shared, cfg)
}

/// 停掉子进程：先 SIGTERM 给它收尾时间，5 秒后 SIGKILL。返回是否真的停掉了一个进程。
pub fn terminate(shared: &crate::supervisor::Shared) -> bool {
    let mut st = shared.server.lock().unwrap_or_else(|p| p.into_inner());
    terminate_locked(&mut st)
}

fn terminate_locked(st: &mut ServerState) -> bool {
    let Some(mut child) = st.child.take() else {
        st.pid = None;
        st.started_at = None;
        return false;
    };
    let pid = child.id() as i32;
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut exited: Option<std::process::ExitStatus> = None;
    while std::time::Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                exited = Some(status);
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(100)),
            Err(_) => break,
        }
    }
    if exited.is_none() {
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        exited = child.wait().ok();
    }
    if let Some(status) = exited {
        st.last_exit = status.code().map(|c| c as i64);
    }
    st.pid = None;
    st.started_at = None;
    true
}

/// 重启：停掉再拉起。
pub fn restart(shared: &crate::supervisor::Shared, cfg: &Config) -> Result<Value, String> {
    {
        let mut st = shared.server.lock().unwrap_or_else(|p| p.into_inner());
        let _ = terminate_locked(&mut st);
        spawn_locked(&mut st, shared, cfg)
    }
}

/// server.log 最后 n 行（单行截断）。
pub fn logs(data_dir: &Path, tail: usize) -> Vec<String> {
    let text = match std::fs::read_to_string(log_path(data_dir)) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.chars().take(300).collect())
        .collect();
    let start = lines.len().saturating_sub(tail);
    lines[start..].to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn args_and_binary_resolution() {
        let mut cfg = Config::default_for(Path::new("/tmp/x"));
        let db = db_path(Path::new("/tmp/data"));
        let args = server_args(&cfg, &db);
        assert_eq!(args, vec!["--db", "/tmp/data/gemini.db", "--port", "8083"]);
        cfg.server_binary = "/tmp/custom/gemini-web2api".to_string();
        assert_eq!(resolve_binary(&cfg), PathBuf::from("/tmp/custom/gemini-web2api"));
        cfg.server_binary = "~/custom/gemini-web2api".to_string();
        let resolved = resolve_binary(&cfg);
        assert!(!resolved.to_string_lossy().contains('~'), "{resolved:?}");
    }
}
