//! Checkout-specific process identity and verified stop, run off the host event loop.
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Record {
    pub pid: u32,
    pub ppid: u32,
    pub born: String,
    pub command: String,
}
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub root_dir: String,
    pub entry: String,
    pub exec_path: String,
}
pub fn same(a: &Record, b: &Record) -> bool {
    a.pid == b.pid && a.born == b.born && a.command == b.command
}
fn output(mut cmd: Command, timeout: Duration) -> io::Result<String> {
    // Drain output concurrently: a large process table must not deadlock a full pipe.
    use std::io::Read;
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .take(16 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break s;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "process inspection timed out",
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader
        .join()
        .map_err(|_| io::Error::other("process inspection reader failed"))??;
    if !status.success() {
        return Err(io::Error::other("process inspection failed"));
    }
    if bytes.len() > 16 * 1024 * 1024 {
        return Err(io::Error::other(
            "process inspection output exceeded 16 MiB",
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
pub fn table() -> io::Result<Vec<Record>> {
    if cfg!(windows) {
        let mut cmd = Command::new("powershell.exe");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        cmd.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); Get-CimInstance Win32_Process | Select-Object ProcessId,ParentProcessId,CreationDate,CommandLine | ConvertTo-Json -Compress",
        ]);
        let raw = output(cmd, Duration::from_secs(10))?;
        let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(io::Error::other)?;
        let items = if let Some(items) = parsed.as_array() {
            items.clone()
        } else {
            vec![parsed]
        };
        return Ok(items
            .into_iter()
            .filter_map(|p| {
                Some(Record {
                    pid: p.get("ProcessId")?.as_u64()? as u32,
                    ppid: p.get("ParentProcessId")?.as_u64()? as u32,
                    born: crate::js::serde::js_string(
                        p.get("CreationDate").unwrap_or(&serde_json::Value::Null),
                    ),
                    command: p
                        .get("CommandLine")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .into(),
                })
            })
            .collect());
    }
    let mut cmd = Command::new("/bin/ps");
    cmd.args(["-axo", "pid=,ppid=,lstart=,args="])
        .env("LC_ALL", "C");
    let raw = output(cmd, Duration::from_secs(5))?;
    static PS_LINE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let re = PS_LINE_RE.get_or_init(|| {
        Regex::new(r"^\s*(\d+)\s+(\d+)\s+(.+?\s+[\d:]+\s+\d{4})\s+(.+)$")
            .expect("static process regex")
    });
    Ok(raw
        .lines()
        .filter_map(|line| {
            let m = re.captures(line)?;
            Some(Record {
                pid: m[1].parse().ok()?,
                ppid: m[2].parse().ok()?,
                born: m[3].into(),
                command: m[4].into(),
            })
        })
        .collect())
}
pub fn cwd(pid: u32) -> Option<String> {
    if cfg!(target_os = "linux") {
        return std::fs::canonicalize(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
    }
    if cfg!(target_os = "macos") {
        let mut cmd = Command::new("/usr/sbin/lsof");
        cmd.args(["-a", "-p", &pid.to_string(), "-d", "cwd", "-Fn"]);
        return output(cmd, Duration::from_secs(3))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix('n').map(str::to_owned));
    }
    None
}
fn gateway_args(r: &Record, current: u32) -> Option<String> {
    if r.pid == current || r.pid <= 1 {
        return None;
    }
    static GATEWAY_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let command = r.command.replace("\\012", " ").replace('"', "");
    let re = GATEWAY_RE.get_or_init(|| {
        Regex::new(r"^(?:\S*[/\\])?multicc-gateway(?:\.exe)?(?:\s|$)").expect("gateway pattern")
    });
    let m = re.find(&command)?;
    let args = command[m.end()..].trim();
    args.split_whitespace()
        .any(|s| s == "serve")
        .then(|| args.to_owned())
}
pub fn gateway_needs_cwd(r: &Record, current: u32) -> bool {
    gateway_args(r, current).is_some()
}
fn normalize_compare_path(path: &str, windows: bool) -> String {
    if !windows {
        return path.to_owned();
    }
    let stripped = crate::git_binary::strip_windows_verbatim_str(path);
    stripped.replace('/', "\\").to_ascii_lowercase()
}

fn contains_cwd_flag(args: &str, root_dir: &str, windows: bool) -> bool {
    if !windows {
        return format!(" {args} ").contains(&format!(" --cwd {root_dir} "));
    }
    let norm_args = normalize_compare_path(args, true);
    let norm_root = normalize_compare_path(root_dir, true);
    format!(" {norm_args} ").contains(&format!(" --cwd {norm_root} "))
}

pub fn gateway(r: &Record, c: &Config, current: u32, dir: Option<&str>) -> bool {
    let Some(args) = gateway_args(r, current) else {
        return false;
    };
    let dir_matches = dir.is_some_and(|d| {
        normalize_compare_path(d, cfg!(windows))
            == normalize_compare_path(&c.root_dir, cfg!(windows))
    });
    dir_matches || contains_cwd_flag(&args, &c.root_dir, cfg!(windows))
}
// Preserve the legacy short circuit: only a serve-mode gateway or relative
// Node entry can inspect cwd. Absolute Node entries do not need an OS lookup.
pub fn server_needs_cwd(r: &Record, c: &Config, current: u32) -> bool {
    gateway_needs_cwd(r, current)
        || (!server(r, c, current, None, None) && server(r, c, current, Some(&c.root_dir), None))
}
pub fn server(
    r: &Record,
    c: &Config,
    current: u32,
    dir: Option<&str>,
    parent: Option<(&Record, Option<&str>)>,
) -> bool {
    if r.pid == current || r.pid <= 1 {
        return false;
    }
    if gateway(r, c, current, dir) {
        return true;
    }
    static NODE_BIN_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static EVAL_FLAG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static FLAGS_ONLY_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let command = r.command.replace('"', "");
    let start = if command.starts_with(&(c.exec_path.clone() + " ")) {
        Some(c.exec_path.len())
    } else {
        NODE_BIN_RE
            .get_or_init(|| Regex::new(r"^(?:\S*[/\\])?node(?:js|\.exe)?\s").expect("node pattern"))
            .find(&command)
            .map(|m| m.end())
    };
    let Some(start) = start else {
        return false;
    };
    let args = command[start..].trim();
    if EVAL_FLAG_RE
        .get_or_init(|| Regex::new(r"(?:^|\s)(?:-e|--eval|-p|--print)(?:\s|=|$)").unwrap())
        .is_match(args)
    {
        return false;
    }
    let flags_re =
        FLAGS_ONLY_RE.get_or_init(|| Regex::new(r"^(?:--[\w-]+(?:=[^\s]+)?\s+)*$").unwrap());
    let main = |entry: &str| {
        let padded = format!(" {args} ");
        let Some(at) = padded.find(&format!(" {entry} ")) else {
            return false;
        };
        flags_re.is_match(&args[..at])
    };
    let matched = main(&c.entry)
        || (["server.js", "./server.js", ".", "./"]
            .iter()
            .any(|s| main(s))
            && dir == Some(c.root_dir.as_str()));
    matched && !parent.is_some_and(|(p, d)| gateway(p, c, current, d))
}
pub fn restarter(r: &Record, c: &Config, current: u32) -> bool {
    if r.pid == current || r.pid <= 1 {
        return false;
    }
    static SHELL_PREFIX_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RESTART_SH_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    let command = r.command.replace('"', "");
    SHELL_PREFIX_RE
        .get_or_init(|| Regex::new(r"^(?:\S*[/\\])?(?:ba|z)?sh\s").unwrap())
        .is_match(&command)
        && command.contains(
            Path::new(&c.root_dir)
                .join("logs")
                .join("restart-")
                .to_string_lossy()
                .as_ref(),
        )
        && RESTART_SH_RE
            .get_or_init(|| Regex::new(r"restart\.sh(?:\s|$)").unwrap())
            .is_match(&command)
}
pub fn descendants(table: &[Record], roots: &[Record], excluded: &HashSet<u32>) -> Vec<Record> {
    let mut selected = roots.to_vec();
    let mut ids: HashSet<_> = roots.iter().map(|r| r.pid).collect();
    loop {
        let mut changed = false;
        for r in table {
            if !excluded.contains(&r.pid) && ids.contains(&r.ppid) && ids.insert(r.pid) {
                selected.push(r.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    selected.retain(|r| !excluded.contains(&r.pid));
    selected
}
pub fn ancestors(table: &[Record], roots: &[Record], current: u32) -> HashSet<u32> {
    let servers: HashSet<_> = roots.iter().map(|r| r.pid).collect();
    let mut excluded = HashSet::new();
    let mut pid = current;
    while pid > 1 && !servers.contains(&pid) && excluded.insert(pid) {
        pid = table
            .iter()
            .find(|r| r.pid == pid)
            .map(|r| r.ppid)
            .unwrap_or(0);
    }
    excluded
}
fn signal(r: &Record, name: &str, snapshot: &[Record]) -> io::Result<bool> {
    if !snapshot.iter().any(|now| same(r, now)) {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        let sig = match name {
            "SIGINT" => libc::SIGINT,
            "SIGTERM" => libc::SIGTERM,
            _ => libc::SIGKILL,
        };
        if unsafe { libc::kill(r.pid as libc::pid_t, sig) } == 0 {
            return Ok(true);
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::ESRCH) {
            return Ok(false);
        }
        Err(e)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut command = Command::new("taskkill.exe");
        command
            .args(["/PID", &r.pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        if name == "SIGKILL" {
            command.arg("/F");
        }
        command.status().map(|s| s.success())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (r, name);
        Err(io::Error::other("process signals unsupported"))
    }
}
pub fn servers(table: &[Record], c: &Config, current: u32) -> Vec<Record> {
    let mut dirs = HashMap::new();
    let mut directory = |r: &Record| dirs.entry(r.pid).or_insert_with(|| cwd(r.pid)).clone();
    let mut selected = Vec::new();
    for r in table {
        let dir = if server_needs_cwd(r, c, current) {
            directory(r)
        } else {
            None
        };
        if gateway(r, c, current, dir.as_deref()) {
            selected.push(r.clone());
            continue;
        }
        if !server(r, c, current, dir.as_deref(), None) {
            continue;
        }
        let parent = table.iter().find(|p| p.pid == r.ppid);
        let parent_dir = parent
            .filter(|p| gateway_needs_cwd(p, current))
            .and_then(&mut directory);
        if server(
            r,
            c,
            current,
            dir.as_deref(),
            parent.map(|p| (p, parent_dir.as_deref())),
        ) {
            selected.push(r.clone());
        }
    }
    selected
}
pub fn stop(c: &Config, current: u32, grace: Duration) -> io::Result<Vec<String>> {
    let mut log = Vec::new();
    let mut snapshot = table()?;
    let roots = servers(&snapshot, c, current);
    let excluded = ancestors(&snapshot, &roots, current);
    let restarters: Vec<_> = snapshot
        .iter()
        .filter(|r| restarter(r, c, current) && !excluded.contains(&r.pid))
        .cloned()
        .collect();
    for r in &restarters {
        signal(r, "SIGKILL", &snapshot)?;
    }
    if !restarters.is_empty() {
        log.push(format!(
            "Cancelled pending restart(s): {}",
            restarters
                .iter()
                .map(|r| r.pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    let mut owned = descendants(&snapshot, &roots, &excluded);
    log.push(format!(
        "Stopping MultiCC PID(s): {}",
        if roots.is_empty() {
            "none".into()
        } else {
            roots
                .iter()
                .map(|r| r.pid.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        }
    ));
    for r in &roots {
        signal(r, "SIGINT", &snapshot)?;
    }
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        snapshot = table()?;
        let live: Vec<_> = owned
            .iter()
            .filter(|r| snapshot.iter().any(|n| same(r, n)))
            .cloned()
            .collect();
        for r in descendants(&snapshot, &live, &excluded) {
            if let Some(prev) = owned.iter_mut().find(|v| v.pid == r.pid) {
                *prev = r;
            } else {
                owned.push(r);
            }
        }
        if !roots.iter().any(|r| snapshot.iter().any(|n| same(r, n))) {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    snapshot = table()?;
    for r in owned.iter().rev() {
        signal(r, "SIGTERM", &snapshot)?;
    }
    thread::sleep(Duration::from_millis(250));
    snapshot = table()?;
    for r in owned.iter().rev() {
        signal(r, "SIGKILL", &snapshot)?;
    }
    for _ in 0..20 {
        snapshot = table()?;
        if !owned.iter().any(|r| snapshot.iter().any(|n| same(r, n))) {
            log.push("MultiCC stopped".into());
            return Ok(log);
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(io::Error::other(
        "old MultiCC processes did not exit; refusing to start a duplicate",
    ))
}
pub fn root_config(root: &Path, exec_path: String) -> io::Result<Config> {
    let canonical = std::fs::canonicalize(root)?;
    let root = crate::git_binary::strip_windows_verbatim(&canonical).into_owned();
    Ok(Config {
        root_dir: root.to_string_lossy().into_owned(),
        entry: PathBuf::from(&root)
            .join("server.js")
            .to_string_lossy()
            .into_owned(),
        exec_path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_cwd_flag_matches_case_insensitively_and_without_verbatim_prefix() {
        assert!(contains_cwd_flag(
            r"serve --cwd C:\Users\Pan\MultiCC --stdin-lifeline",
            r"\\?\c:\users\pan\multicc",
            true
        ));
        assert!(contains_cwd_flag(
            "serve --cwd C:/Users/Pan/MultiCC --no-node",
            r"C:\Users\pan\MultiCC",
            true
        ));
        assert!(!contains_cwd_flag(
            r"serve --cwd C:\Users\Pan\Other",
            r"C:\Users\Pan\MultiCC",
            true
        ));
    }
}
