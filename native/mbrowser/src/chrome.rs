use crate::cdp;
use crate::error::{MbError, MbResult};
use crate::paths as P;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserCandidate {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(
        rename = "minimumSystemVersion",
        skip_serializing_if = "Option::is_none"
    )]
    pub minimum_system_version: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub archs: Vec<String>,
    pub compatible: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub fn os_version() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
    }
    None
}

pub fn host_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    }
}

pub fn macos_tier(version: Option<&str>) -> &'static str {
    let Some(v) = version else {
        return "unknown";
    };
    let major: u32 = v
        .split('.')
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if major == 0 {
        "unknown"
    } else if major < 11 {
        "unsupported"
    } else if major < 13 {
        "legacy"
    } else if major < 14 {
        "transitional"
    } else {
        "current"
    }
}

pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let pa: Vec<u64> = a.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    let pb: Vec<u64> = b.split('.').map(|s| s.parse().unwrap_or(0)).collect();
    let len = pa.len().max(pb.len());
    for i in 0..len {
        let va = *pa.get(i).unwrap_or(&0);
        let vb = *pb.get(i).unwrap_or(&0);
        match va.cmp(&vb) {
            std::cmp::Ordering::Equal => continue,
            ord => return ord,
        }
    }
    std::cmp::Ordering::Equal
}

fn plist_string(plist: &str, key: &str) -> Option<String> {
    let pat = format!(
        r"<key>{}</key>\s*<string>([^<]*)</string>",
        regex::escape(key)
    );
    let re = Regex::new(&pat).ok()?;
    let cap = re.captures(plist)?;
    Some(cap.get(1)?.as_str().trim().to_string())
}

fn cpu_name(cputype: u32) -> Option<&'static str> {
    match cputype {
        0x0100_0007 => Some("x86_64"),
        0x0100_000c => Some("arm64"),
        0x0000_0007 => Some("i386"),
        0x0000_000c => Some("arm"),
        _ => None,
    }
}

pub fn read_macho_archs(binary: &Path) -> Vec<String> {
    let Ok(mut f) = fs::File::open(binary) else {
        return Vec::new();
    };
    use std::io::Read;
    let mut buf = [0u8; 256];
    let n = f.read(&mut buf).unwrap_or(0);
    if n < 8 {
        return Vec::new();
    }
    let be_magic = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let le_magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let mut out = Vec::new();
    if be_magic == 0xcafe_babe || be_magic == 0xcafe_babf {
        let count = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]).min(12) as usize;
        for i in 0..count {
            let off = 8 + i * 20;
            if off + 4 > n {
                break;
            }
            let cpu = u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            if let Some(name) = cpu_name(cpu) {
                if !out.iter().any(|x| x == name) {
                    out.push(name.to_string());
                }
            }
        }
    } else if le_magic == 0xfeed_facf || le_magic == 0xfeed_face {
        let cpu = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
        if let Some(name) = cpu_name(cpu) {
            out.push(name.to_string());
        }
    }
    out
}

pub fn inspect_macos_bundle(
    bundle: &Path,
    os_ver: Option<&str>,
    arch: &str,
) -> Option<BrowserCandidate> {
    let plist_path = bundle.join("Contents").join("Info.plist");
    let plist = fs::read_to_string(&plist_path).ok()?;
    let exe_name = plist_string(&plist, "CFBundleExecutable")?;
    let exe_path = bundle.join("Contents").join("MacOS").join(&exe_name);
    if !exe_path.is_file() {
        return None;
    }
    let version = plist_string(&plist, "CFBundleShortVersionString");
    let min_sys = plist_string(&plist, "LSMinimumSystemVersion");
    let archs = read_macho_archs(&exe_path);

    let mut compatible = true;
    let mut reason = None;
    let mut note = None;

    if let (Some(cur), Some(min_v)) = (os_ver, min_sys.as_deref()) {
        if compare_versions(cur, min_v) == std::cmp::Ordering::Less {
            compatible = false;
            reason = Some(format!("requires macOS {min_v}+ (this Mac is {cur})"));
        }
    }

    if compatible && !archs.is_empty() {
        if arch == "arm64" {
            if !archs.iter().any(|a| a == "arm64") {
                if archs.iter().any(|a| a == "x86_64") {
                    note = Some("x86_64 binary on arm64 (runs via Rosetta)".to_string());
                } else {
                    compatible = false;
                    reason = Some(format!("unsupported archs: {}", archs.join(",")));
                }
            }
        } else if (arch == "x64" || arch == "x86_64") && !archs.iter().any(|a| a == "x86_64") {
            compatible = false;
            reason = Some(format!(
                "binary is {} only (this Mac is x86_64)",
                archs.join(",")
            ));
        }
    }

    let name = bundle
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or(exe_name);

    Some(BrowserCandidate {
        path: exe_path.to_string_lossy().into_owned(),
        bundle: Some(bundle.to_string_lossy().into_owned()),
        name,
        version,
        minimum_system_version: min_sys,
        archs,
        compatible,
        reason,
        note,
    })
}

pub fn discover_browsers() -> Vec<BrowserCandidate> {
    let mut out = Vec::new();
    let home = P::home_dir();
    let arch = host_arch();

    if cfg!(target_os = "macos") {
        let os_ver = os_version();
        let app_names = [
            "Google Chrome.app",
            "Chromium.app",
            "Google Chrome for Testing.app",
            "Microsoft Edge.app",
            "Brave Browser.app",
        ];
        for dir in [PathBuf::from("/Applications"), home.join("Applications")] {
            for app in app_names {
                let b = dir.join(app);
                if b.is_dir() {
                    if let Some(c) = inspect_macos_bundle(&b, os_ver.as_deref(), arch) {
                        out.push(c);
                    }
                }
            }
        }
        let legacy_root = home.join(".multicc").join("legacy-chrome");
        if let Ok(kits) = fs::read_dir(&legacy_root) {
            let mut kit_dirs: Vec<PathBuf> = kits
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            kit_dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
            for kit in kit_dirs {
                if let Ok(subs) = fs::read_dir(&kit) {
                    for sub in subs.flatten() {
                        let sp = sub.path();
                        let sname = sub.file_name().to_string_lossy().into_owned();
                        if sp.is_dir() && sname.starts_with("chrome-mac") {
                            if let Ok(apps) = fs::read_dir(&sp) {
                                for a in apps.flatten() {
                                    let ap = a.path();
                                    if ap.extension().and_then(|e| e.to_str()) == Some("app") {
                                        if let Some(c) =
                                            inspect_macos_bundle(&ap, os_ver.as_deref(), arch)
                                        {
                                            out.push(c);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    } else if cfg!(windows) {
        let cands = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files\Chromium\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ];
        for p in cands {
            let path = Path::new(p);
            if path.is_file() {
                out.push(BrowserCandidate {
                    path: p.to_string(),
                    bundle: None,
                    name: path
                        .file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "chrome".to_string()),
                    version: None,
                    minimum_system_version: None,
                    archs: Vec::new(),
                    compatible: true,
                    reason: None,
                    note: None,
                });
            }
        }
    } else {
        let names = [
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "chrome",
        ];
        if let Some(path_var) = std::env::var_os("PATH") {
            for name in names {
                for dir in std::env::split_paths(&path_var) {
                    let cand = dir.join(name);
                    if cand.is_file() {
                        out.push(BrowserCandidate {
                            path: cand.to_string_lossy().into_owned(),
                            bundle: None,
                            name: name.to_string(),
                            version: None,
                            minimum_system_version: None,
                            archs: Vec::new(),
                            compatible: true,
                            reason: None,
                            note: None,
                        });
                        break;
                    }
                }
            }
        }
    }
    out
}

pub fn choose_browser(explicit: Option<&str>) -> MbResult<BrowserCandidate> {
    let override_path = explicit
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            std::env::var("MBROWSER_CHROME")
                .ok()
                .filter(|s| !s.is_empty())
        });

    if let Some(raw) = override_path {
        let p = PathBuf::from(&raw);
        if cfg!(target_os = "macos") && raw.ends_with(".app") {
            if !p.is_dir() {
                return Err(MbError::new(
                    "browser_missing",
                    format!("--browser points at {raw}, which does not exist"),
                ));
            }
            let os_ver = os_version();
            let c = inspect_macos_bundle(&p, os_ver.as_deref(), host_arch()).ok_or_else(|| {
                MbError::new(
                    "browser_missing",
                    format!("invalid macOS app bundle: {raw}"),
                )
            })?;
            if !c.compatible {
                return Err(MbError::new(
                    "browser_incompatible",
                    format!(
                        "{} is not compatible: {}",
                        c.path,
                        c.reason.as_deref().unwrap_or("incompatible")
                    ),
                ));
            }
            return Ok(c);
        }
        if !p.is_file() {
            return Err(MbError::new(
                "browser_missing",
                format!("--browser points at {raw}, which does not exist"),
            ));
        }
        if cfg!(target_os = "macos") {
            if let Some(bundle) = p
                .parent()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .filter(|b| b.extension().and_then(|e| e.to_str()) == Some("app"))
            {
                let os_ver = os_version();
                if let Some(c) = inspect_macos_bundle(bundle, os_ver.as_deref(), host_arch()) {
                    if !c.compatible {
                        return Err(MbError::new(
                            "browser_incompatible",
                            format!(
                                "{} is not compatible: {}",
                                c.path,
                                c.reason.as_deref().unwrap_or("incompatible")
                            ),
                        ));
                    }
                    return Ok(c);
                }
            }
        }
        return Ok(BrowserCandidate {
            path: raw,
            bundle: None,
            name: p
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "chrome".to_string()),
            version: None,
            minimum_system_version: None,
            archs: Vec::new(),
            compatible: true,
            reason: None,
            note: None,
        });
    }

    let cands = discover_browsers();
    if let Some(ok) = cands.iter().find(|c| c.compatible) {
        return Ok(ok.clone());
    }
    if let Some(first) = cands.first() {
        return Err(MbError::new(
            "browser_incompatible",
            format!(
                "no compatible browser found (checked {}; {}: {})",
                cands.len(),
                first.path,
                first.reason.as_deref().unwrap_or("incompatible")
            ),
        ));
    }
    Err(MbError::new(
        "browser_missing",
        "no Chrome/Chromium browser found; install Chrome or pass --browser / set MBROWSER_CHROME",
    ))
}

pub fn chrome_args(
    user_data_dir: &Path,
    headless: bool,
    mock_keychain: bool,
    extra: &[String],
) -> Vec<String> {
    let mut args = vec![
        format!("--user-data-dir={}", user_data_dir.display()),
        "--remote-debugging-port=0".to_string(),
        "--remote-debugging-address=127.0.0.1".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-default-apps".to_string(),
        "--disable-sync".to_string(),
        "--disable-features=Translate,MediaRouter,ChromeSigninIntercept".to_string(),
        "--disable-session-crashed-bubble".to_string(),
        "--hide-crash-restore-bubble".to_string(),
        "--noerrdialogs".to_string(),
        "--disable-backgrounding-occluded-windows".to_string(),
        "--disable-renderer-backgrounding".to_string(),
        "--disable-background-timer-throttling".to_string(),
        "--disable-hang-monitor".to_string(),
        "--disable-prompt-on-repost".to_string(),
    ];
    if headless {
        args.push("--headless=new".to_string());
        args.push("--window-size=1440,900".to_string());
    }
    if mock_keychain {
        args.push("--use-mock-keychain".to_string());
    }
    if cfg!(target_os = "linux") {
        args.push("--password-store=basic".to_string());
    }
    args.extend(extra.iter().cloned());
    args.push("about:blank".to_string());
    args
}

pub fn patch_preferences(user_data_dir: &Path) {
    let pref_path = user_data_dir.join("Default").join("Preferences");
    let Ok(raw) = fs::read_to_string(&pref_path) else {
        return;
    };
    let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    if let Some(obj) = val.as_object_mut() {
        let profile = obj
            .entry("profile".to_string())
            .or_insert_with(|| json!({}));
        if let Some(pobj) = profile.as_object_mut() {
            pobj.insert("exit_type".to_string(), json!("Normal"));
            pobj.insert("exited_cleanly".to_string(), json!(true));
        }
        let _ = P::write_json(&pref_path, &val);
    }
}

pub fn resolve_mock_keychain(
    user_data_dir: &Path,
    requested: bool,
) -> MbResult<(bool, Option<String>)> {
    let marker = user_data_dir.join(P::MOCK_KEYCHAIN_MARKER);
    let seeded = user_data_dir.join(P::SEEDED_MARKER);
    let has_marker = marker.is_file();
    let has_seeded = seeded.is_file();

    if requested && has_seeded {
        return Err(MbError::new(
            "keychain_mode",
            "this profile was seeded from the everyday Chrome keychain and cannot switch to --mock-keychain",
        ));
    }
    if requested && !has_marker {
        let non_empty = fs::read_dir(user_data_dir)
            .ok()
            .map(|mut d| d.next().is_some())
            .unwrap_or(false);
        if non_empty {
            return Err(MbError::new(
                "keychain_mode",
                "cannot enable --mock-keychain on an existing profile directory; create a fresh profile instead",
            ));
        }
        return Ok((true, None));
    }
    if !requested && has_marker {
        return Ok((
            true,
            Some(
                "profile was created with --mock-keychain; keeping --use-mock-keychain".to_string(),
            ),
        ));
    }
    Ok((requested, None))
}

pub fn pin_mock_keychain(user_data_dir: &Path) -> MbResult<()> {
    P::ensure_dir(user_data_dir, 0o700)?;
    P::write_file_0600(&user_data_dir.join(P::MOCK_KEYCHAIN_MARKER), "1\n")
}

pub fn singleton_lock_holder(user_data_dir: &Path) -> Option<u32> {
    let lock = user_data_dir.join("SingletonLock");
    let target = fs::read_link(&lock).ok()?;
    let s = target.to_string_lossy();
    let pid_str = s.rsplit('-').next()?;
    let pid: u32 = pid_str.parse().ok()?;
    if P::process_alive(pid) {
        Some(pid)
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct ActivePort {
    pub port: u16,
    pub ws_path: String,
}

pub fn read_dev_tools_active_port(user_data_dir: &Path) -> Option<ActivePort> {
    let raw = fs::read_to_string(user_data_dir.join("DevToolsActivePort")).ok()?;
    let mut lines = raw.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    let ws_path = lines
        .next()
        .map(str::to_string)
        .unwrap_or_else(|| "/devtools/browser".to_string());
    Some(ActivePort { port, ws_path })
}

pub async fn port_open(port: u16, host: &str, timeout_ms: u64) -> bool {
    let addr = format!("{host}:{port}");
    tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn spawn_chrome(
    exe: &str,
    user_data_dir: &Path,
    headless: bool,
    mock_keychain: bool,
    log_path: &Path,
    extra: &[String],
) -> MbResult<std::process::Child> {
    P::ensure_dir(user_data_dir, 0o700)?;
    if mock_keychain {
        pin_mock_keychain(user_data_dir)?;
    }
    patch_preferences(user_data_dir);
    let _ = fs::remove_file(user_data_dir.join("DevToolsActivePort"));

    if let Some(parent) = log_path.parent() {
        P::ensure_dir(parent, 0o700)?;
    }
    let log_out = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)
        .map_err(|e| MbError::new("io", format!("open log {}: {e}", log_path.display())))?;
    let log_err = log_out
        .try_clone()
        .map_err(|e| MbError::new("io", format!("clone log fd: {e}")))?;

    let args = chrome_args(user_data_dir, headless, mock_keychain, extra);
    let mut cmd = Command::new(exe);
    cmd.args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_out))
        .stderr(Stdio::from(log_err));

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
        .map_err(|e| MbError::new("chrome_spawn", format!("failed to launch {exe}: {e}")))
}

pub async fn wait_for_ready(
    user_data_dir: &Path,
    child: &mut std::process::Child,
    timeout_ms: u64,
) -> MbResult<(u16, String, Value)> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(MbError::new(
                "chrome_exit",
                format!("Chrome exited early during startup ({status})"),
            ));
        }
        if let Some(ap) = read_dev_tools_active_port(user_data_dir) {
            if let Ok(ver) = cdp::fetch_version("127.0.0.1", ap.port, 2000).await {
                if let Some(ws) = ver.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                    return Ok((ap.port, ws.to_string(), ver));
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    let security_hint = if cfg!(target_os = "macos") {
        let running = Command::new("pgrep")
            .args(["-x", "SecurityAgent"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if running {
            " (macOS SecurityAgent keychain dialog is open — unlock it or use --mock-keychain)"
        } else {
            ""
        }
    } else {
        ""
    };
    Err(MbError::new(
        "chrome_timeout",
        format!("Chrome did not expose DevTools within {timeout_ms}ms{security_hint}"),
    ))
}

pub fn is_our_chrome(pid: u32, user_data_dir: &Path) -> bool {
    if !P::process_alive(pid) {
        return false;
    }
    #[cfg(unix)]
    {
        let out = Command::new("ps")
            .args(["-o", "command=", "-p", &pid.to_string()])
            .output();
        if let Ok(o) = out {
            let cmd = String::from_utf8_lossy(&o.stdout);
            let needle = format!("--user-data-dir={}", user_data_dir.display());
            return cmd.contains(&needle);
        }
        false
    }
    #[cfg(not(unix))]
    {
        let _ = user_data_dir;
        true
    }
}

pub async fn stop_chrome(pid: Option<u32>, port: Option<u16>, user_data_dir: &Path) {
    if let Some(p) = port {
        if let Ok(ver) = cdp::fetch_version("127.0.0.1", p, 2000).await {
            if let Some(ws) = ver.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                if let Ok(client) = cdp::CdpClient::connect(ws, 3000).await {
                    let _ = client.send("Browser.close", json!({}), None, 5000).await;
                    client.close();
                }
            }
        }
    }
    let Some(pid) = pid else {
        return;
    };
    if !is_our_chrome(pid, user_data_dir) {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !P::process_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    #[cfg(unix)]
    {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let d2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < d2 {
            if !P::process_alive(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if is_our_chrome(pid, user_data_dir) {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/F"])
            .output();
    }
}
