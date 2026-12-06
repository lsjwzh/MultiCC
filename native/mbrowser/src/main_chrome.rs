use crate::chrome as CH;
use crate::error::{MbError, MbResult};
use crate::paths as P;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const MAIN_NAME: &str = "main";
pub const LAUNCH_TIMEOUT_MS: u64 = 30_000;
pub const ENABLE_HINT: &str = "Open chrome://inspect/#remote-debugging in the everyday Chrome and enable \"Allow remote debugging for this browser instance\" (Chrome remembers it across restarts). Do not quit or kill the user's browser.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MainInspection {
    pub dir: String,
    pub exists: bool,
    pub running: bool,
    pub pid: Option<u32>,
    pub port: Option<u16>,
    pub debuggable: bool,
    #[serde(rename = "remoteDebuggingRemembered")]
    pub remote_debugging_remembered: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launched: Option<bool>,
}

pub fn main_user_data_dir() -> PathBuf {
    if let Ok(v) = std::env::var("MBROWSER_MAIN_USER_DATA_DIR") {
        if !v.is_empty() {
            let p = PathBuf::from(v);
            if p.is_absolute() {
                return p;
            }
            if let Ok(cwd) = std::env::current_dir() {
                return cwd.join(p);
            }
            return p;
        }
    }
    let home = P::home_dir();
    if cfg!(target_os = "macos") {
        home.join("Library")
            .join("Application Support")
            .join("Google")
            .join("Chrome")
    } else if cfg!(windows) {
        let local = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        local.join("Google").join("Chrome").join("User Data")
    } else {
        let xdg = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        xdg.join("google-chrome")
    }
}

pub fn main_executable() -> Option<String> {
    if let Ok(v) = std::env::var("MBROWSER_MAIN_CHROME") {
        if !v.is_empty() {
            let p = Path::new(&v);
            if p.exists() {
                return Some(v);
            }
            return None;
        }
    }
    let home = P::home_dir();
    if cfg!(target_os = "macos") {
        for p in [
            PathBuf::from("/Applications/Google Chrome.app"),
            home.join("Applications").join("Google Chrome.app"),
        ] {
            if p.exists() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
        None
    } else if cfg!(windows) {
        let roots: Vec<PathBuf> = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
            .iter()
            .filter_map(|k| std::env::var(k).ok())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect();
        for r in roots {
            let p = r
                .join("Google")
                .join("Chrome")
                .join("Application")
                .join("chrome.exe");
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
        None
    } else {
        for p in [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/opt/google/chrome/chrome",
        ] {
            if Path::new(p).is_file() {
                return Some(p.to_string());
            }
        }
        None
    }
}

pub fn remembered_switch(dir: &Path) -> Option<bool> {
    let ls = P::read_json(&dir.join("Local State"))?;
    let val = ls
        .get("devtools")
        .and_then(|d| d.get("remote_debugging"))
        .and_then(|r| r.get("user-enabled"))
        .and_then(Value::as_bool);
    Some(val == Some(true))
}

pub async fn inspect(dir_override: Option<&Path>) -> MainInspection {
    let dir = dir_override
        .map(PathBuf::from)
        .unwrap_or_else(main_user_data_dir);
    let exists = dir.join("Local State").is_file();

    let (pid, mut running) = if cfg!(windows) {
        let out = Command::new("tasklist")
            .args(["/FI", "IMAGENAME eq chrome.exe", "/NH"])
            .output()
            .ok();
        let found = out
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .to_lowercase()
                    .contains("chrome.exe")
            })
            .unwrap_or(false);
        (None, found)
    } else {
        let holder = CH::singleton_lock_holder(&dir);
        (holder, holder.is_some())
    };

    let mut listening_port = None;
    if let Some(ap) = CH::read_dev_tools_active_port(&dir) {
        if CH::port_open(ap.port, "127.0.0.1", 1000).await {
            listening_port = Some(ap.port);
            running = true;
        }
    }

    MainInspection {
        dir: dir.to_string_lossy().into_owned(),
        exists,
        running,
        pid,
        port: listening_port,
        debuggable: listening_port.is_some(),
        remote_debugging_remembered: remembered_switch(&dir),
        launched: None,
    }
}

pub fn launch_main() -> MbResult<()> {
    let Some(exe) = main_executable() else {
        return Err(MbError::new(
            "main_missing",
            "Google Chrome is not installed in the usual place; set MBROWSER_MAIN_CHROME",
        ));
    };

    if cfg!(target_os = "macos") && exe.ends_with(".app") {
        let mut cmd = Command::new("open");
        cmd.args(["-g", "-a", &exe])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd.spawn()
            .map_err(|e| MbError::new("main_launch_failed", format!("open -g -a {exe}: {e}")))?;
        return Ok(());
    }

    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    cmd.spawn()
        .map_err(|e| MbError::new("main_launch_failed", format!("spawn {exe}: {e}")))?;
    Ok(())
}

pub async fn ensure_main(
    dir_override: Option<&Path>,
    allow_launch: bool,
    timeout_ms: u64,
) -> MbResult<MainInspection> {
    let mut before = inspect(dir_override).await;
    if before.debuggable {
        before.launched = Some(false);
        return Ok(before);
    }
    if before.running {
        return Err(MbError::new(
            "main_not_debuggable",
            format!(
                "the everyday Chrome is running without remote debugging enabled. {ENABLE_HINT}"
            ),
        ));
    }
    if !allow_launch {
        return Err(MbError::new(
            "main_not_running",
            "the everyday Chrome is not running",
        ));
    }
    launch_main()?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut now = inspect(dir_override).await;
        if now.debuggable {
            now.launched = Some(true);
            return Ok(now);
        }
    }
    let now = inspect(dir_override).await;
    if now.running {
        return Err(MbError::new(
            "main_not_debuggable",
            format!(
                "launched the everyday Chrome, but remote debugging is not enabled. {ENABLE_HINT}"
            ),
        ));
    }
    Err(MbError::new(
        "main_launch_failed",
        format!("launched Chrome, but it did not become ready within {timeout_ms}ms"),
    ))
}
