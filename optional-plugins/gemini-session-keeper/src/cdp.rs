use crate::config::Config;
use crate::core::parse_singleton_lock;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct ChromeSession {
    child: Child,
    write: UnixStream,
    read: BufReader<UnixStream>,
    /// 还没收齐 `\0` 结尾的半条消息。
    pending: Vec<u8>,
    next_id: u64,
    closed: bool,
    stderr_tail: Arc<Mutex<Vec<String>>>,
}

fn child_fd(stream: &UnixStream) -> Result<OwnedFd, String> {
    let fd = unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) };
    if fd < 0 {
        return Err("创建 Chrome 私有调试管道失败".to_string());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

pub fn profile_in_use(profile_dir: &Path) -> u32 {
    let lock_path = profile_dir.join("SingletonLock");
    let Ok(target) = std::fs::read_link(&lock_path) else {
        return 0;
    };
    let pid = parse_singleton_lock(&target.to_string_lossy());
    if pid == 0 {
        return 0;
    }
    if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
        return 0;
    }
    let output = Command::new("/bin/ps")
        .args(["-p", &pid.to_string(), "-o", "command="])
        .output();
    let Ok(out) = output else {
        return 0;
    };
    let cmd = String::from_utf8_lossy(&out.stdout);
    if cmd.contains(&profile_dir.to_string_lossy().to_string()) {
        pid
    } else {
        0
    }
}

impl ChromeSession {
    pub fn launch(cfg: &Config, profile_dir: &Path) -> Result<Self, String> {
        let busy = profile_in_use(profile_dir);
        if busy > 0 {
            return Err(format!(
                "资料目录正被另一个 Chrome 占用（pid {busy}）。请先完全退出该 Chrome（⌘Q），或更换资料目录。"
            ));
        }
        std::fs::create_dir_all(profile_dir)
            .map_err(|e| format!("创建资料目录 {} 失败：{e}", profile_dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(profile_dir, std::fs::Permissions::from_mode(0o700));
        }

        let (parent_write, child_read) = UnixStream::pair().map_err(|e| e.to_string())?;
        let (child_write, parent_read) = UnixStream::pair().map_err(|e| e.to_string())?;
        parent_write
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| e.to_string())?;
        parent_read
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|e| e.to_string())?;

        let input_fd = child_fd(&child_read)?;
        let output_fd = child_fd(&child_write)?;
        let fd3 = input_fd.as_raw_fd();
        let fd4 = output_fd.as_raw_fd();

        let mut command = Command::new(&cfg.chrome_path);
        command
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--remote-debugging-pipe")
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--hide-crash-restore-bubble")
            .arg("--window-size=1100,820");
        if cfg.headless {
            command.arg("--headless=new");
        }
        for extra in &cfg.chrome_args {
            command.arg(extra);
        }
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        unsafe {
            command.pre_exec(move || {
                if libc::dup2(fd3, 3) < 0 || libc::dup2(fd4, 4) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        let mut child = command
            .spawn()
            .map_err(|e| format!("启动 Chrome 失败（{}）：{e}", cfg.chrome_path))?;
        drop(input_fd);
        drop(output_fd);
        drop(child_read);
        drop(child_write);

        let stderr_tail: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail = stderr_tail.clone();
            std::thread::spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim().to_string();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if let Ok(mut guard) = tail.lock() {
                        guard.push(trimmed);
                        if guard.len() > 30 {
                            guard.remove(0);
                        }
                    }
                }
            });
        }

        Ok(Self {
            child,
            write: parent_write,
            read: BufReader::new(parent_read),
            pending: Vec::new(),
            next_id: 1,
            closed: false,
            stderr_tail,
        })
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn try_exit_status(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(Some(status)) => {
                self.closed = true;
                Some(format!("{status}"))
            }
            _ => None,
        }
    }

    pub fn wait_ready(&mut self, timeout: Duration) -> Result<String, String> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.try_exit_status() {
                let tail = self.stderr_hint();
                return Err(if tail.is_empty() {
                    format!("Chrome 启动后立即退出（{status}）")
                } else {
                    format!("Chrome 启动后立即退出（{status}）：{tail}")
                });
            }
            match self.call("Browser.getVersion", json!({}), None, Duration::from_secs(3)) {
                Ok(result) => {
                    let product = result
                        .get("product")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .trim_start_matches("Chrome/")
                        .to_string();
                    return Ok(product);
                }
                Err(err) => {
                    if self.closed {
                        return Err(format!("Chrome 调试管道已断开：{err}"));
                    }
                    if Instant::now() >= deadline {
                        return Err(format!("Chrome {} 秒内未响应调试管道：{err}", timeout.as_secs()));
                    }
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }

    fn stderr_hint(&self) -> String {
        let guard = match self.stderr_tail.lock() {
            Ok(g) => g,
            Err(_) => return String::new(),
        };
        let filtered: Vec<&str> = guard
            .iter()
            .map(String::as_str)
            .filter(|line| {
                let lc = line.to_ascii_lowercase();
                lc.contains("error")
                    || lc.contains("fail")
                    || lc.contains("cannot")
                    || lc.contains("singleton")
            })
            .collect();
        let start = filtered.len().saturating_sub(3);
        filtered[start..].join(" | ")
    }

    pub fn call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value, String> {
        if self.closed {
            return Err("Chrome 调试管道已关闭".to_string());
        }
        let id = self.next_id;
        self.next_id += 1;
        let mut frame = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session_id {
            frame["sessionId"] = json!(sid);
        }
        let mut bytes = serde_json::to_vec(&frame).map_err(|e| e.to_string())?;
        bytes.push(0);
        if let Err(err) = self.write.write_all(&bytes) {
            self.closed = true;
            return Err(format!("{method} 写入失败：{err}"));
        }

        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                return Err(format!("{method}: {}ms 内没有响应", timeout.as_millis()));
            }
            // 读超时（250ms）可能落在一条消息中间：读到的半截留在 pending 里，下次接着拼，
            // 不能丢，否则后面的消息全错位。
            match self.read.read_until(0, &mut self.pending) {
                Ok(0) => {
                    self.closed = true;
                    return Err("Chrome 调试管道已关闭".to_string());
                }
                Ok(_) => {
                    if self.pending.last() != Some(&0) {
                        continue;
                    }
                    let mut frame = std::mem::take(&mut self.pending);
                    frame.pop();
                    if frame.is_empty() {
                        continue;
                    }
                    let Ok(msg) = serde_json::from_slice::<Value>(&frame) else {
                        continue;
                    };
                    if msg.get("id").and_then(Value::as_u64) == Some(id) {
                        if let Some(err) = msg.get("error") {
                            let message = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("CDP error");
                            let data = err.get("data").and_then(Value::as_str).unwrap_or("");
                            return Err(if data.is_empty() {
                                format!("{method}: {message}")
                            } else {
                                format!("{method}: {message} {data}")
                            });
                        }
                        return Ok(msg.get("result").cloned().unwrap_or_else(|| json!({})));
                    }
                }
                Err(err)
                    if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
                {
                    if self.try_exit_status().is_some() {
                        return Err("Chrome 已退出".to_string());
                    }
                }
                Err(err) => {
                    self.closed = true;
                    return Err(format!("{method} 读取失败：{err}"));
                }
            }
        }
    }

    pub fn with_page<F, T>(&mut self, target_id: &str, f: F) -> Result<T, String>
    where
        F: FnOnce(&mut Self, &str) -> Result<T, String>,
    {
        let attached = self.call(
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
            None,
            Duration::from_secs(10),
        )?;
        let session_id = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| "Target.attachToTarget 未返回 sessionId".to_string())?
            .to_string();
        let result = f(self, &session_id);
        let _ = self.call(
            "Target.detachFromTarget",
            json!({ "sessionId": session_id }),
            None,
            Duration::from_secs(3),
        );
        result
    }

    pub fn window_of(&mut self, target_id: &str) -> Result<(i64, String), String> {
        let res = self.call(
            "Browser.getWindowForTarget",
            json!({ "targetId": target_id }),
            None,
            Duration::from_secs(10),
        )?;
        let window_id = res.get("windowId").and_then(Value::as_i64).unwrap_or(0);
        let state = res
            .pointer("/bounds/windowState")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        Ok((window_id, state))
    }

    pub fn bring_up(&mut self, target_id: &str) -> Result<String, String> {
        let (window_id, state) = self.window_of(target_id)?;
        if window_id > 0 && state == "minimized" {
            self.call(
                "Browser.setWindowBounds",
                json!({ "windowId": window_id, "bounds": { "windowState": "normal" } }),
                None,
                Duration::from_secs(10),
            )?;
        }
        self.call(
            "Target.activateTarget",
            json!({ "targetId": target_id }),
            None,
            Duration::from_secs(10),
        )?;
        let (_, after) = self.window_of(target_id)?;
        Ok(if after.is_empty() {
            "normal".to_string()
        } else {
            after
        })
    }

    pub fn minimize(&mut self, target_id: &str) -> Result<String, String> {
        let (window_id, state) = self.window_of(target_id)?;
        if window_id <= 0 {
            return Ok("unknown".to_string());
        }
        if state != "minimized" {
            self.call(
                "Browser.setWindowBounds",
                json!({ "windowId": window_id, "bounds": { "windowState": "minimized" } }),
                None,
                Duration::from_secs(10),
            )?;
        }
        let (_, after) = self.window_of(target_id)?;
        Ok(if after.is_empty() {
            "unknown".to_string()
        } else {
            after
        })
    }

    pub fn close_gracefully(&mut self) {
        if !self.closed {
            let _ = self.call("Browser.close", json!({}), None, Duration::from_secs(3));
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < deadline {
            if self.try_exit_status().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.closed = true;
    }
}

impl Drop for ChromeSession {
    fn drop(&mut self) {
        self.close_gracefully();
    }
}
