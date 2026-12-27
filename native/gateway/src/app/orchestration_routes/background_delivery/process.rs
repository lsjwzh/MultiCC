//! Detached process files retain the layout used by the compatibility host.
use multicc_core::auth_runtime::now_ms;
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

const DONE: &str = "__MULTICC_DETACHED_DONE__";

pub(super) struct Job(PathBuf);

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn small_file(path: &Path, cap: u64) -> Result<Option<Vec<u8>>, String> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let mut data = Vec::new();
    file.take(cap + 1).read_to_end(&mut data).map_err(error)?;
    if data.len() as u64 > cap {
        return Err(format!("detached metadata exceeds {cap} bytes"));
    }
    Ok(Some(data))
}

fn tail(path: &Path) -> Result<String, String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error.to_string()),
    };
    let len = file.metadata().map_err(error)?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(12_000)))
        .map_err(error)?;
    let mut data = Vec::new();
    file.take(12_000).read_to_end(&mut data).map_err(error)?;
    let text = String::from_utf8_lossy(&data);
    let mut count = 0;
    let start = text.char_indices().rev().find_map(|(i, c)| {
        count += c.len_utf16();
        (count > 3000).then_some(i + c.len_utf8())
    });
    Ok(text[start.unwrap_or(0)..].to_owned())
}

fn alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        i32::try_from(pid).is_ok_and(|pid| {
            if pid <= 0 {
                return false;
            }
            // Signal zero checks whether the recorded process exists.
            (unsafe { libc::kill(pid, 0) == 0 })
                || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        })
    }
    #[cfg(windows)]
    {
        multicc_core::restart_process::ProcessObserver::open(pid)
            .and_then(|observer| observer.exited())
            .is_ok_and(|exited| !exited)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

impl Job {
    pub(super) fn new(root: &Path, id: &str) -> Result<Self, String> {
        if !id.strip_prefix("d_").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix.len() <= 126
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        }) {
            return Err("invalid detached task id".into());
        }
        Ok(Self(root.join("detached").join(id)))
    }

    pub(super) async fn read(&self) -> Result<Value, String> {
        let dir = self.0.clone();
        tokio::task::spawn_blocking(move || Self(dir).read_sync())
            .await
            .map_err(error)?
    }

    fn read_sync(&self) -> Result<Value, String> {
        let dir = &self.0;
        let Some(meta) = small_file(&dir.join("meta.json"), 512 * 1024)? else {
            return Ok(Value::Null);
        };
        let meta: Value = serde_json::from_slice(&meta).map_err(error)?;
        let start_marker = small_file(&dir.join("started"), 128)?;
        let started = start_marker.is_some();
        let raw_pid = small_file(&dir.join("pid"), 128)?;
        let parse_pid = |bytes: &[u8]| std::str::from_utf8(bytes).ok()?.trim().parse::<u32>().ok();
        let pid = raw_pid
            .as_deref()
            .and_then(parse_pid)
            .or_else(|| start_marker.as_deref().and_then(parse_pid))
            .or_else(|| meta["pid"].as_u64().and_then(|v| u32::try_from(v).ok()));
        // Check the marker after liveness. The wrapper can finish between the
        // two reads and always publishes its completion before exiting.
        let running = started && pid.is_some_and(alive);
        let marker = small_file(&dir.join("done"), 512)?;
        let done = marker
            .as_deref()
            .and_then(|v| std::str::from_utf8(v).ok())
            .filter(|v| v.contains(DONE));
        let exit = done
            .and_then(|v| v.split_once("exit="))
            .and_then(|(_, v)| v.trim().parse::<i32>().ok());
        let log = dir.join("output.log");
        Ok(json!({
            "id":dir.file_name().and_then(|n| n.to_str()),"label":meta["label"],
            "command":meta["command"],"cwd":meta["cwd"],"startedAt":meta["startedAt"],
            "started":started,"pid":pid,"running":done.is_none() && running,
            "done":done.is_some(),"exitCode":exit,"logPath":log,"logTail":tail(&log)?,
        }))
    }

    pub(super) async fn launch(
        &self,
        spec: &Value,
        home: &Path,
        session: &str,
        base_url: &str,
    ) -> Result<Value, String> {
        let (dir, spec, home) = (self.0.clone(), spec.clone(), home.to_owned());
        let prep = tokio::task::spawn_blocking(move || {
            let mut dirs = fs::DirBuilder::new();
            dirs.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                dirs.mode(0o700);
            }
            dirs.create(&dir).map_err(error)?;
            let meta_path = dir.join("meta.json");
            let log_path = dir.join("output.log");
            let cwd = spec["cwd"]
                .as_str()
                .map(PathBuf::from)
                .unwrap_or_else(|| home.clone());
            let command = spec["command"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("command required")?;
            let label = spec["label"].clone();
            let id = dir
                .file_name()
                .and_then(|v| v.to_str())
                .ok_or("invalid detached directory")?;
            if !meta_path.try_exists().map_err(error)? {
                // Publish the complete file before any wrapper starts. Every
                // concurrent contender is using the same immutable operation.
                let nonce = multicc_core::random_id::random_uuid_v4().map_err(error)?;
                let temp = dir.join(format!("meta.{nonce}.tmp"));
                let mut file = private_open(&temp, true)?;
                let body = json!({"id":id,"label":label,"command":command,
                    "cwd":cwd,"startedAt":now_ms() as i64});
                let result = (|| {
                    file.write_all(body.to_string().as_bytes()).map_err(error)?;
                    file.sync_all().map_err(error)?;
                    // Close handle before hard_link/rename/remove so Windows does not reject it.
                    drop(file);
                    match fs::hard_link(&temp, &meta_path) {
                        Ok(()) => Ok(()),
                        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
                        Err(e) => {
                            #[cfg(windows)]
                            {
                                // exFAT / FAT32 volumes do not support hard links; fall back to rename.
                                if !meta_path.exists() && fs::rename(&temp, &meta_path).is_ok() {
                                    return Ok(());
                                }
                                if meta_path.exists() {
                                    return Ok(());
                                }
                            }
                            Err(e.to_string())
                        }
                    }
                })();
                let _ = fs::remove_file(temp);
                result?;
            }
            let stdout = private_open(&log_path, false)?;
            let stderr = stdout.try_clone().map_err(error)?;
            let cwd = if cwd.is_dir() { cwd } else { home };
            Ok::<_, String>((dir, cwd, stdout, stderr, command.to_owned()))
        })
        .await
        .map_err(error)??;
        let (dir, cwd, stdout, stderr, command) = prep;
        #[cfg(unix)]
        let pid = {
            // Arguments carry paths and the requested command literally. The
            // noclobber marker elects exactly one wrapper across gateway restarts.
            let script = r#"umask 077
if (set -C; printf '%s\n' "$$" > "$1/started") 2>/dev/null; then
    printf '%s\n' "$$" > "$1/pid"
    /bin/sh -c "$2"
    code=$?
    temp="$1/done.tmp.$$"
    printf '%s exit=%s\n' '__MULTICC_DETACHED_DONE__' "$code" > "$temp"
    mv -f "$temp" "$1/done"
fi"#;
            let mut process = Command::new("/bin/sh");
            process
                .args(["-c", script, "multicc-detached"])
                .arg(&dir)
                .arg(command)
                .current_dir(cwd)
                .env("MULTICC_SESSION_ID", session)
                .env("MULTICC_BASE_URL", base_url)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr);
            unsafe {
                process.pre_exec(|| {
                    if libc::setsid() == -1 {
                        return Err(std::io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            let mut child = process.spawn().map_err(error)?;
            let pid = child.id();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            pid
        };
        #[cfg(windows)]
        let pid = {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let started_path = dir.join("started");
            let mut elected = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&started_path)
            {
                Ok(file) => Some(file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                Err(e) => return Err(e.to_string()),
            };
            if let Some(mut started_file) = elected.take() {
                let mut process = Command::new("cmd.exe");
                process.args(["/D", "/S", "/C"]);
                process.as_std_mut().raw_arg(format!("\"{command}\""));
                process
                    .current_dir(cwd)
                    .env("MULTICC_SESSION_ID", session)
                    .env("MULTICC_BASE_URL", base_url)
                    .stdin(Stdio::null())
                    .stdout(stdout)
                    .stderr(stderr)
                    .creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
                let mut child = match process.spawn() {
                    Ok(child) => child,
                    Err(e) => {
                        drop(started_file);
                        let _ = fs::remove_file(&started_path);
                        return Err(e.to_string());
                    }
                };
                let pid = child.id();
                if let Some(pid_num) = pid {
                    let text = format!("{pid_num}\n");
                    let _ = started_file.write_all(text.as_bytes());
                    let _ = fs::write(dir.join("pid"), text.as_bytes());
                }
                drop(started_file);
                let done_dir = dir.clone();
                tokio::spawn(async move {
                    let code = child
                        .wait()
                        .await
                        .ok()
                        .and_then(|status| status.code())
                        .unwrap_or(1);
                    let temp = done_dir.join(format!("done.tmp.{}", pid.unwrap_or(0)));
                    let marker = format!("{DONE} exit={code}\n");
                    if fs::write(&temp, marker.as_bytes()).is_ok() {
                        let _ = fs::rename(&temp, done_dir.join("done"));
                    }
                });
                pid
            } else {
                None
            }
        };
        let mut state = self.read().await?;
        if state["started"] != true {
            state["pid"] = json!(pid);
        }
        Ok(state)
    }
}

fn private_open(path: &Path, new: bool) -> Result<File, String> {
    let mut options = OpenOptions::new();
    if new {
        options.write(true).create_new(true);
    } else {
        options.append(true).create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options.open(path).map_err(error)
}

pub(super) fn result(op: &Value, state: &Value) -> Option<(Value, String)> {
    let label = op["spec"]["label"].as_str().unwrap_or_default();
    let tail = state["logTail"].as_str().unwrap_or_default();
    if state["done"] == true {
        let exit = &state["exitCode"];
        let status = if exit == 0 { "completed" } else { "failed" };
        let prefix = op["spec"]["injectPrefix"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("[后台任务完成] {label}"));
        let marker = exit
            .as_i64()
            .map(|code| format!("{DONE} exit={code}\n"))
            .unwrap_or_default();
        return Some((
            json!({"status":status,"exitCode":exit,"logTail":tail}),
            format!("{prefix}\n{marker}----- output tail -----\n{tail}"),
        ));
    }
    // A newly elected wrapper can briefly have neither a pid file nor a
    // completion marker. Legacy markers may be empty, so allow time to settle.
    if state["started"] != true
        || state["running"] == true
        || state["startedAt"]
            .as_f64()
            .is_some_and(|at| now_ms() - at < 2000.0)
    {
        return None;
    }
    let message = format!("🔇【后台任务已中断】{label} 的进程已不存在，且没有完成标记；系统未自动重跑，以避免重复外部副作用。");
    Some((
        json!({"status":"interrupted","error":"detached process is no longer alive and no completion marker exists",
        "exitCode":null,"logTail":tail,"deliveryText":message}),
        message,
    ))
}
