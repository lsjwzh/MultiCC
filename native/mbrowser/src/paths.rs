use crate::error::{MbError, MbResult};
use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const SOCKET_PATH_MAX: usize = 100;
pub const MOCK_KEYCHAIN_MARKER: &str = ".multicc-mock-keychain";
pub const SEEDED_MARKER: &str = ".multicc-seeded";

fn name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$").unwrap())
}

pub fn validate_name(name: &str) -> bool {
    name_re().is_match(name)
}

pub fn require_name(name: &str) -> MbResult<&str> {
    if !validate_name(name) {
        let quoted = serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""));
        return Err(MbError::usage(format!(
            "invalid profile name {quoted}: 1-64 characters, must start with a letter or digit, then letters/digits/_/-"
        )));
    }
    Ok(name)
}

pub fn default_profile() -> String {
    std::env::var("MBROWSER_PROFILE")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "main".to_string())
}

pub fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    if let Ok(h) = std::env::var("USERPROFILE") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    PathBuf::from(".")
}

pub fn state_dir() -> PathBuf {
    let base = std::env::var("MULTICC_DATA_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".multicc"));
    base.join("browser")
}

pub fn run_dir() -> PathBuf {
    state_dir().join("run")
}

pub fn profile_config_dir() -> PathBuf {
    state_dir().join("profiles")
}

pub fn default_profile_root() -> PathBuf {
    if let Ok(dir) = std::env::var("MBROWSER_PROFILES_DIR") {
        if !dir.is_empty() {
            let p = PathBuf::from(dir);
            if p.is_absolute() {
                return p;
            }
            if let Ok(cwd) = std::env::current_dir() {
                return cwd.join(p);
            }
            return p;
        }
    }
    if cfg!(target_os = "macos") {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("MultiCC")
            .join("browser-use")
    } else {
        state_dir().join("profiles")
    }
}

pub fn profile_dir(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    Ok(default_profile_root().join(name))
}

pub fn config_path(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    Ok(profile_config_dir().join(format!("{name}.json")))
}

pub fn state_path(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    Ok(run_dir().join(format!("{name}.json")))
}

pub fn log_path(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    Ok(run_dir().join(format!("{name}.log")))
}

pub fn lock_path(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    Ok(run_dir().join(format!("{name}.lock")))
}

pub fn registry_path() -> PathBuf {
    state_dir().join("sites.json")
}

pub fn routes_path() -> PathBuf {
    state_dir().join("routes.json")
}

pub fn short_socket_dir() -> PathBuf {
    #[cfg(unix)]
    let uid = unsafe { libc::getuid() };
    #[cfg(not(unix))]
    let uid = 0u32;
    std::env::temp_dir().join(format!("mbrowser-{uid}"))
}

pub fn socket_path(name: &str) -> MbResult<PathBuf> {
    require_name(name)?;
    let full = run_dir().join(format!("{name}.sock"));
    let full_str = full.to_string_lossy();
    if full_str.len() <= SOCKET_PATH_MAX {
        return Ok(full);
    }
    let mut hasher = Sha1::new();
    hasher.update(full_str.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(short_socket_dir().join(format!("{hex}.sock")))
}

pub fn ensure_dir(dir: &Path, mode: u32) -> MbResult<()> {
    fs::create_dir_all(dir)
        .map_err(|e| MbError::new("io", format!("failed to create {}: {e}", dir.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode));
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

pub fn ensure_state_dirs() -> MbResult<()> {
    ensure_dir(&state_dir(), 0o700)?;
    ensure_dir(&run_dir(), 0o700)?;
    ensure_dir(&profile_config_dir(), 0o700)?;
    Ok(())
}

pub fn read_json(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_json(path: &Path, value: &Value) -> MbResult<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent, 0o700)?;
    }
    let mut body = serde_json::to_string_pretty(value)
        .map_err(|e| MbError::new("io", format!("failed to serialize json: {e}")))?;
    body.push('\n');

    let pid = std::process::id();
    let tmp = PathBuf::from(format!("{}.tmp-{pid}", path.display()));
    {
        use std::io::Write;
        #[cfg(unix)]
        let mut f = {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| MbError::new("io", format!("write {}: {e}", tmp.display())))?
        };
        #[cfg(not(unix))]
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| MbError::new("io", format!("write {}: {e}", tmp.display())))?;
        f.write_all(body.as_bytes())
            .map_err(|e| MbError::new("io", format!("write {}: {e}", tmp.display())))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| {
        MbError::new(
            "io",
            format!("rename {} -> {}: {e}", tmp.display(), path.display()),
        )
    })?;
    Ok(())
}

pub fn write_file_0600(path: &Path, content: &str) -> MbResult<()> {
    if let Some(parent) = path.parent() {
        ensure_dir(parent, 0o700)?;
    }
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(path)
            .map_err(|e| MbError::new("io", format!("write {}: {e}", path.display())))?;
        f.write_all(content.as_bytes())
            .map_err(|e| MbError::new("io", format!("write {}: {e}", path.display())))?;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        fs::write(path, content)
            .map_err(|e| MbError::new("io", format!("write {}: {e}", path.display())))?;
    }
    Ok(())
}

pub fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        err.raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output();
        match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()),
            Err(_) => false,
        }
    }
}

pub fn env_map() -> HashMap<String, String> {
    std::env::vars().collect()
}

pub fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}
