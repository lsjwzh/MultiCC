//! Process operations for a registry-owned service row. The caller serializes
//! start, stop and registry edits and commits the next row in that registry.
//! A failed start commit must mean that the next row did not become visible.
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::fs::OpenOptions;
#[cfg_attr(windows, allow(unused_imports))] // json! only feeds the unix signal block
use serde_json::{json, Value};
use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

pub const IDENTITY_FIELD: &str = "_managedServiceProcess";
const LOG_TAIL_BYTES: u64 = 16 * 1024;

#[derive(Debug)]
pub struct Error {
    pub status: u16,
    pub message: String,
}

impl Error {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

fn log_location(root: &Path, row: &Value) -> Result<(PathBuf, String), Error> {
    let id = row["id"]
        .as_str()
        .filter(|id| row["kind"] == "service" && crate::docs_memory_routes::valid_artifact_id(id))
        .ok_or_else(|| Error::new(404, "entry not found"))?;
    Ok((root.join("docs-registry-logs"), format!("{id}.log")))
}

fn open_log(dir: &Path, name: &str, append: bool) -> io::Result<std::fs::File> {
    let dir = crate::artifact_cleanup::files::open_root(dir)?;
    let mut options = OpenOptions::new();
    options
        .read(!append)
        .append(append)
        .create(append)
        .follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NONBLOCK);
    }
    let file = dir.open_with(name, &options)?.into_std();
    if !file.metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(file)
}

pub fn tail(root: &Path, row: &Value) -> Result<String, Error> {
    let (dir, name) = log_location(root, row)?;
    let read = || {
        let mut file = match open_log(&dir, &name, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
            Err(error) => return Err(error),
        };
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(size.saturating_sub(LOG_TAIL_BYTES)))?;
        let mut bytes = Vec::new();
        file.take(LOG_TAIL_BYTES).read_to_end(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    };
    read().map_err(|error| Error::new(500, format!("log read failed: {error}")))
}

#[cfg_attr(windows, allow(dead_code))] // the registry poller that reads it is unix-only
fn managed_pid(row: &Value) -> Option<i32> {
    let pid = i32::try_from(row["pid"].as_u64()?).ok()?;
    (pid > 1).then_some(pid)
}

#[cfg(unix)]
fn signal_group(pid: i32, signal: i32) -> io::Result<()> {
    // PID is strictly positive. setsid makes that PID the process group ID.
    if unsafe { libc::kill(-pid, signal) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(unix)]
fn group_exists(pid: i32) -> bool {
    !matches!(signal_group(pid, 0), Err(error) if error.raw_os_error() == Some(libc::ESRCH))
}

/// True when a `setsid`-spawned managed service process group is still alive.
pub fn is_managed_group_alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        pid > 1 && group_exists(pid)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

#[cfg(target_os = "linux")]
fn process_birth(pid: i32) -> Option<String> {
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let start_ticks = stat.rsplit_once(')')?.1.split_ascii_whitespace().nth(19)?;
    Some(format!("{}:{start_ticks}", boot.trim()))
}

#[cfg(target_os = "macos")]
fn process_birth(pid: i32) -> Option<String> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let written = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if written != size {
        return None;
    }
    let info = unsafe { info.assume_init() };
    Some(format!(
        "{}:{}",
        info.pbi_start_tvsec, info.pbi_start_tvusec
    ))
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
fn process_birth(_pid: i32) -> Option<String> {
    None
}

#[cfg(unix)]
fn group_identity(pid: i32) -> Option<String> {
    if unsafe { libc::getpgid(pid) == pid && libc::getsid(pid) == pid } {
        process_birth(pid)
    } else {
        None
    }
}

/// Start and persist a process group before returning the legacy service DTO.
/// If the registry write fails, terminate and reap the process just started.
#[cfg(unix)]
pub fn start(
    root: &Path,
    row: &Value,
    commit: impl FnOnce(&Value) -> Result<(), String>,
) -> Result<Value, Error> {
    use std::{
        net::{Ipv4Addr, SocketAddr, TcpStream},
        os::unix::{fs::DirBuilderExt, process::CommandExt},
        process::{Command, Stdio},
        time::Duration,
    };

    let (dir, name) = log_location(root, row)?;
    let port = row["port"]
        .as_u64()
        .and_then(|p| u16::try_from(p).ok())
        .or_else(|| url::Url::parse(row["url"].as_str()?).ok()?.port())
        .filter(|p| *p != 0);
    let listening = port.is_some_and(|port| {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_ok()
    });
    if row["status"] == "up" && port.is_none()
        || row["pidSource"] == "spawned" && managed_pid(row).is_some_and(group_exists)
        || listening
    {
        return Err(Error::new(409, "already running"));
    }
    let command = row["startCmd"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new(400, "no startCmd registered — cannot start"))?;
    if let Some(cwd) = row["cwd"].as_str().filter(|cwd| !cwd.is_empty()) {
        if !Path::new(cwd).is_dir() {
            if crate::docs_memory_routes::is_worktree_path(cwd) {
                let hint = match crate::docs_memory_routes::normalize_dir_text(cwd) {
                    Some(main_dir) => {
                        format!("；如代码已合入主仓，请将服务的 cwd 改为 {main_dir} 后重试")
                    }
                    None => "；如代码已合入主仓，请将服务的 cwd 改为主仓目录后重试".to_owned(),
                };
                return Err(Error::new(
                    409,
                    format!(
                        "工作目录不存在（临时任务 worktree 已被回收且无法自动解冻）：{cwd}{hint}"
                    ),
                ));
            }
            return Err(Error::new(400, format!("工作目录不存在：{cwd}")));
        }
    }
    let spawn = || {
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let sink = open_log(&dir, &name, true)?;
        let mut child = Command::new("/bin/sh");
        child.arg("-c").arg(command);
        if let Some(cwd) = row["cwd"].as_str().filter(|cwd| !cwd.is_empty()) {
            child.current_dir(cwd);
        }
        // The pre-exec closure calls only an async-signal-safe syscall.
        unsafe {
            child.pre_exec(|| {
                if libc::setsid() == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        }
        child
            .stdin(Stdio::null())
            .stdout(sink.try_clone()?)
            .stderr(sink)
            .spawn()
    };
    let mut child = spawn().map_err(|error| Error::new(500, format!("spawn failed: {error}")))?;
    let pid = child.id() as i32;
    let rollback = |child: &mut std::process::Child| {
        let _ = signal_group(pid, libc::SIGKILL);
        let _ = child.kill();
        let _ = child.wait();
    };
    let Some(identity) = group_identity(pid) else {
        rollback(&mut child);
        return Err(Error::new(
            500,
            "spawn failed: process identity unavailable",
        ));
    };
    let mut next = row.clone();
    next["pid"] = json!(pid);
    next["pidSource"] = json!("spawned");
    next["status"] = json!("starting");
    next["startedAt"] = json!(crate::docs_memory_routes::iso_time(now_ms()));
    next["logFile"] = json!(dir.join(name));
    next[IDENTITY_FIELD] = json!(identity);
    if let Err(error) = commit(&next) {
        rollback(&mut child);
        return Err(Error::new(500, error));
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(next)
}

#[cfg(unix)]
pub fn stop(
    root: &Path,
    row: &Value,
    commit: impl FnOnce(&Value) -> Result<(), String>,
) -> Result<Value, Error> {
    log_location(root, row)?;
    let pid = managed_pid(row).ok_or_else(|| Error::new(409, "no known pid — nothing to stop"))?;
    if group_exists(pid) {
        let identity = group_identity(pid);
        if row["pidSource"] != "spawned"
            || identity.is_none()
            || row[IDENTITY_FIELD].as_str() != identity.as_deref()
        {
            return Err(Error::new(
                409,
                "process identity unavailable — cannot stop",
            ));
        }
        if let Err(error) = signal_group(pid, libc::SIGTERM) {
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(Error::new(500, format!("kill failed: {error}")));
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while group_exists(pid) {
            if group_identity(pid).is_some_and(|current| Some(current) != identity) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return Err(Error::new(409, "service is still stopping"));
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    } else if row["pidSource"] != "spawned" {
        return Err(Error::new(
            409,
            "process identity unavailable — cannot stop",
        ));
    }
    let mut next = row.clone();
    next["pid"] = Value::Null;
    next["pidSource"] = Value::Null;
    next["status"] = json!("down");
    next["stoppedAt"] = json!(crate::docs_memory_routes::iso_time(now_ms()));
    next.as_object_mut()
        .expect("service row is an object")
        .remove(IDENTITY_FIELD);
    commit(&next).map_err(|error| Error::new(500, error))?;
    Ok(next)
}

#[cfg(not(unix))]
pub fn start(
    _root: &Path,
    _row: &Value,
    _commit: impl FnOnce(&Value) -> Result<(), String>,
) -> Result<Value, Error> {
    Err(Error::new(
        500,
        "spawn failed: managed service processes require Unix",
    ))
}

#[cfg(not(unix))]
pub fn stop(
    _root: &Path,
    _row: &Value,
    _commit: impl FnOnce(&Value) -> Result<(), String>,
) -> Result<Value, Error> {
    Err(Error::new(
        500,
        "kill failed: managed service processes require Unix",
    ))
}

#[cfg(unix)]
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn start_reports_clear_error_for_missing_worktree_and_regular_cwd() {
        let root = std::env::temp_dir().join(format!(
            "multicc-process-cwd-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let missing_wt = root
            .join("repo")
            .join(".multicc-worktrees")
            .join("task-dead");
        let wt_row = json!({
            "id": "doc_wt",
            "kind": "service",
            "startCmd": "echo ok",
            "cwd": missing_wt.to_string_lossy(),
        });
        let err = start(&root, &wt_row, |_| Ok(())).unwrap_err();
        assert_eq!(err.status, 409);
        assert!(err.message.contains("worktree"), "{}", err.message);
        assert!(
            err.message.contains(&root.join("repo").to_string_lossy().to_string()),
            "{}",
            err.message
        );

        let missing_dir = root.join("does-not-exist");
        let regular_row = json!({
            "id": "doc_reg",
            "kind": "service",
            "startCmd": "echo ok",
            "cwd": missing_dir.to_string_lossy(),
        });
        let err = start(&root, &regular_row, |_| Ok(())).unwrap_err();
        assert_eq!(err.status, 400);
        assert!(err.message.contains("工作目录不存在"), "{}", err.message);

        let _ = std::fs::remove_dir_all(&root);
    }
}
