use crate::js::{is_js_whitespace, JsString};
use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

pub const DEFAULT_FS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);

const CONTAINER_SERVICE_PARTS: &[&str] = &[
    "Library",
    "Containers",
    "com.natfrp.launcher",
    "Data",
    "Library",
    "Application Support",
    "natfrp-service",
];

static IN_FLIGHT_PATHS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct InFlightGuard(PathBuf);
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = IN_FLIGHT_PATHS.lock() {
            set.remove(&self.0);
        }
    }
}

pub fn default_log_dir(home: &Path) -> PathBuf {
    let mut path = home.to_path_buf();
    for part in CONTAINER_SERVICE_PARTS {
        path.push(part);
    }
    path.push("Logs");
    path
}

pub fn default_config_path(home: &Path) -> PathBuf {
    let mut path = home.to_path_buf();
    for part in CONTAINER_SERVICE_PARTS {
        path.push(part);
    }
    path.push("config.json");
    path
}

pub fn is_service_log_name(name: &str) -> bool {
    name.strip_prefix("natfrp-service.")
        .and_then(|s| s.strip_suffix(".log"))
        .is_some_and(|s| s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit()))
}

pub fn read_latest_log_diagnosis(dir: &Path) -> Option<(&'static str, &'static str, String)> {
    let latest = sorted_service_log_names(dir)?.into_iter().next()?;
    let file = dir.join(latest);
    let bytes = std::fs::read(file).ok()?;
    let content = String::from_utf8_lossy(&bytes);
    let (code, reason, detail) = diagnosis(&JsString::from(content.as_ref()))?;
    Some((code, reason, detail.to_string_lossy()))
}

fn sorted_service_log_names(dir: &Path) -> Option<Vec<String>> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            is_service_log_name(&name).then_some(name)
        })
        .collect();
    names.sort_by(|a, b| b.cmp(a));
    Some(names)
}

/// Inspect a single `natfrp-service` log body for whether `tunnel_name`'s most
/// recent lifecycle event is an automatic shutdown by SakuraLauncher.
///
/// Returns `Some(true)` if the tunnel was auto-closed (`隧道持续启动失败, 已关闭该隧道`
/// or `由于出现严重错误, 已关闭该隧道`) with no subsequent start (`开始加载隧道配置`).
/// Returns `Some(false)` if the tunnel was started more recently (e.g. a user later
/// restarted or manually stopped it). Returns `None` if this log has no decisive event
/// for `tunnel_name`.
pub fn tunnel_auto_closed_in_log(content: &str, tunnel_name: &str) -> Option<bool> {
    let name = tunnel_name.trim();
    if name.is_empty() {
        return None;
    }
    let marker = format!(" Tunnel/{name} ");
    for line in content.lines().rev().take(2000) {
        if !line.contains(&marker) {
            continue;
        }
        if line.contains("隧道持续启动失败, 已关闭该隧道")
            || line.contains("由于出现严重错误, 已关闭该隧道")
        {
            return Some(true);
        }
        if line.contains("开始加载隧道配置") {
            return Some(false);
        }
    }
    None
}

pub fn read_latest_tunnel_auto_closed(dir: &Path, tunnel_name: &str) -> bool {
    let Some(names) = sorted_service_log_names(dir) else {
        return false;
    };
    for name in names.into_iter().take(2) {
        let Ok(bytes) = std::fs::read(dir.join(name)) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        if let Some(closed) = tunnel_auto_closed_in_log(&content, tunnel_name) {
            return closed;
        }
    }
    false
}

pub fn parse_launcher_token_json(raw: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let token = parsed.get("token")?.as_str()?.trim();
    if (16..=64).contains(&token.len()) && token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(token.to_owned())
    } else {
        None
    }
}

pub fn read_launcher_token_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    parse_launcher_token_json(&raw)
}

/// Run a potentially blocking container filesystem read on a dedicated OS thread
/// with a bounded timeout and per-path single-flight guard.
///
/// On macOS, reading another sandboxed app's `~/Library/Containers/...` folder
/// can block `open$NOCANCEL` indefinitely while TCC waits for an unclicked
/// modal prompt on an unattended machine. Using a dedicated thread (not the
/// Node main thread or libuv/tokio blocking pools) plus a single-flight latch
/// guarantees the event loop never stalls and stuck prompts never leak threads.
pub async fn run_bounded_fs<T, F>(path: PathBuf, timeout: Duration, work: F) -> Option<T>
where
    T: Send + 'static,
    F: FnOnce(&Path) -> Option<T> + Send + 'static,
{
    {
        let mut set = IN_FLIGHT_PATHS.lock().ok()?;
        if !set.insert(path.clone()) {
            return None;
        }
    }
    let (tx, rx) = tokio::sync::oneshot::channel();
    let worker_path = path.clone();
    let spawned = std::thread::Builder::new()
        .name("sakura-fs-probe".into())
        .spawn(move || {
            let _guard = InFlightGuard(worker_path.clone());
            let value = work(&worker_path);
            let _ = tx.send(value);
        });
    if spawned.is_err() {
        if let Ok(mut set) = IN_FLIGHT_PATHS.lock() {
            set.remove(&path);
        }
        return None;
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(value)) => value,
        _ => None,
    }
}

pub async fn diagnose_dir_bounded(
    dir: PathBuf,
    timeout: Duration,
) -> Option<(&'static str, &'static str, String)> {
    run_bounded_fs(dir, timeout, read_latest_log_diagnosis).await
}

pub async fn read_launcher_token_bounded(path: PathBuf, timeout: Duration) -> Option<String> {
    run_bounded_fs(path, timeout, read_launcher_token_file).await
}

pub async fn was_tunnel_auto_closed_bounded(
    dir: PathBuf,
    tunnel_name: String,
    timeout: Duration,
) -> bool {
    run_bounded_fs(dir, timeout, move |path| {
        Some(read_latest_tunnel_auto_closed(path, &tunnel_name))
    })
    .await
    .unwrap_or(false)
}
const PATTERNS: [(&str, &str, &str); 6] = [
    (
        "流量已耗尽",
        "traffic_exhausted",
        "SakuraFrp 流量耗尽（签到或购买流量后重启隧道）",
    ),
    (
        "只允许中国内地客户端",
        "region_blocked",
        "SakuraFrp 节点仅允许中国内地 IP，疑似走了代理（请将 frpc 与相关域名设为直连）",
    ),
    (
        "隧道持续启动失败",
        "startup_failed_closed",
        "SakuraFrp 隧道连续启动失败已被自动关闭",
    ),
    (
        "登录节点失败",
        "node_login_failed",
        "frpc 登录节点失败（检查网络或更换节点）",
    ),
    (
        r"隧道[^\r\n\x{2028}\x{2029}]{0,12}(不存在|已删除)|(?:不存在|已删除)[^\r\n\x{2028}\x{2029}]{0,8}隧道",
        "tunnel_missing",
        "隧道不存在或已被删除",
    ),
    (
        "登录失败",
        "login_failed",
        "SakuraFrp 登录失败（API 不可达或访问密钥失效）",
    ),
];
pub fn diagnosis(content: &JsString) -> Option<(&'static str, &'static str, JsString)> {
    static SKIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            "由于出现严重错误|frpc 已退出|日志记录|初始化|开始登录|登录成功|开始加载隧道配置",
        )
        .unwrap()
    });
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        PATTERNS
            .iter()
            .map(|(r, _, _)| Regex::new(r).unwrap())
            .collect()
    });
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}[ T][0-9]{2}:[0-9]{2}:[0-9]{2}(\.[0-9]+)?").unwrap()
    });
    for raw in content.as_units().rsplit(|&c| c == 10).take(399) {
        let line = JsString::from_units(raw.to_vec()).trim();
        // JS's original regex has no u flag; its bounds count UTF-16 units.
        let searchable: String = line
            .as_units()
            .iter()
            .map(|&c| char::from_u32(c.into()).unwrap_or('\u{fffd}'))
            .collect();
        if searchable.is_empty() || SKIP.is_match(&searchable) {
            continue;
        }
        if let Some(index) = RULES.iter().position(|re| re.is_match(&searchable)) {
            let mut start = 0;
            if let Some(m) = TIME.find(&searchable) {
                start = m.end();
                while start < line.len() && is_js_whitespace(line.as_units()[start]) {
                    start += 1;
                }
            }
            let (_, code, reason) = PATTERNS[index];
            return Some((
                code,
                reason,
                line.slice_units(start, (start + 240).min(line.len())),
            ));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    fn temp_dir(prefix: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn read_latest_log_diagnosis_picks_newest_valid_log() {
        let dir = temp_dir("multicc-sakura-diag");
        std::fs::write(
            dir.join("natfrp-service.20261128.log"),
            "2026-11-28 01:00:00 登录失败\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("natfrp-service.20261129.log"),
            "2026-11-29 06:20:00 隧道流量已耗尽，请签到\n",
        )
        .unwrap();
        std::fs::write(dir.join("other.log"), "2026-11-30 00:00:00 登录失败\n").unwrap();

        let result = read_latest_log_diagnosis(&dir).expect("should detect diagnosis");
        assert_eq!(result.0, "traffic_exhausted");
        assert!(result.2.contains("流量已耗尽"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_latest_log_diagnosis_returns_none_for_missing_dir() {
        let missing = PathBuf::from("/nonexistent/multicc-sakura-missing-dir");
        assert!(read_latest_log_diagnosis(&missing).is_none());
    }

    #[test]
    fn parse_launcher_token_json_validates_format() {
        let good = r#"{"token":"  AbCdEf1234567890abcd  "}"#;
        assert_eq!(
            parse_launcher_token_json(good).as_deref(),
            Some("AbCdEf1234567890abcd")
        );
        assert!(parse_launcher_token_json(r#"{"token":"short"}"#).is_none());
        assert!(parse_launcher_token_json(r#"{"token":"bad-token-with-dashes-1234"}"#).is_none());
        assert!(parse_launcher_token_json("not json").is_none());
    }

    #[tokio::test]
    async fn run_bounded_fs_times_out_single_flights_and_recovers() {
        let path = PathBuf::from("/virtual/sakura-tcc-stuck-test");
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let calls = Arc::new(AtomicUsize::new(0));

        let gate_worker = gate.clone();
        let calls_worker = calls.clone();
        let start = Instant::now();
        let first = run_bounded_fs(path.clone(), Duration::from_millis(60), move |_| {
            calls_worker.fetch_add(1, Ordering::SeqCst);
            let (lock, cvar) = &*gate_worker;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = cvar.wait(released).unwrap();
            }
            Some("late")
        })
        .await;
        assert!(first.is_none(), "blocked read must time out promptly");
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "timeout should not hang"
        );

        // Second call on the same blocked path must immediately skip without spawning.
        let calls_second = calls.clone();
        let second_start = Instant::now();
        let second = run_bounded_fs(path.clone(), Duration::from_millis(500), move |_| {
            calls_second.fetch_add(1, Ordering::SeqCst);
            Some("should-not-run")
        })
        .await;
        assert!(second.is_none());
        assert!(
            second_start.elapsed() < Duration::from_millis(50),
            "single-flight latch should return immediately"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "must not spawn duplicate thread while path is stuck"
        );

        // Unblock the stuck worker; latch must clear and allow subsequent reads.
        {
            let (lock, cvar) = &*gate;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        let mut recovered = None;
        for _ in 0..40 {
            if let Some(val) =
                run_bounded_fs(path.clone(), Duration::from_millis(200), |_| Some("ok")).await
            {
                recovered = Some(val);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(recovered, Some("ok"));
    }

    #[test]
    fn diagnosis_detects_region_blocked_and_startup_failed_closed() {
        let region = JsString::from(
            "frpc[macair_ssh|Info] 该节点只允许中国内地客户端启动隧道，当前 IP 103.151.173.201 不符合要求 [-3]\n\
             2026-12-25 20:02:34 Error Tunnel/macair_ssh 由于出现严重错误, 已关闭该隧道\n\
             2026-12-25 20:02:34 Info Tunnel/macair_ssh frpc 已退出\n",
        );
        let (code, reason, detail) = diagnosis(&region).expect("should detect region_blocked");
        assert_eq!(code, "region_blocked");
        assert!(reason.contains("中国内地"));
        assert!(detail.to_string_lossy().contains("103.151.173.201"));

        let closed = JsString::from(
            "2026-12-27 15:20:38 Warn Tunnel/multicc 隧道配置加载失败: tls: failed\n\
             2026-12-27 15:20:38 Error Tunnel/multicc 隧道持续启动失败, 已关闭该隧道\n",
        );
        let (code, reason, _) = diagnosis(&closed).expect("should detect startup_failed_closed");
        assert_eq!(code, "startup_failed_closed");
        assert!(reason.contains("自动关闭"));
    }

    #[test]
    fn tunnel_auto_closed_distinguishes_auto_close_from_manual_stop_and_other_tunnels() {
        // Case 1: Startup failed auto-close.
        let startup_fail = "\
2026-12-27 15:19:16 Info Tunnel/multicc 开始加载隧道配置
2026-12-27 15:20:38 Error Tunnel/multicc 隧道持续启动失败, 已关闭该隧道
";
        assert_eq!(
            tunnel_auto_closed_in_log(startup_fail, "multicc"),
            Some(true)
        );
        assert_eq!(tunnel_auto_closed_in_log(startup_fail, "multicc2"), None);
        assert_eq!(tunnel_auto_closed_in_log(startup_fail, "macprocn"), None);

        // Case 2: Fatal error auto-close followed by frpc exit.
        let fatal = "\
2026-12-25 19:00:00 Info Tunnel/macair_ssh 开始加载隧道配置
2026-12-25 20:02:34 Error Tunnel/macair_ssh 由于出现严重错误, 已关闭该隧道
2026-12-25 20:02:34 Info Tunnel/macair_ssh frpc 已退出
";
        assert_eq!(tunnel_auto_closed_in_log(fatal, "macair_ssh"), Some(true));

        // Case 3: Auto-closed earlier, then manually restarted and later manually stopped.
        let manual_stop = "\
2026-12-27 15:20:38 Error Tunnel/multicc 隧道持续启动失败, 已关闭该隧道
2026-12-27 16:39:28 Info Tunnel/multicc 开始加载隧道配置
2026-12-27 17:00:00 Info Tunnel/multicc frpc 已退出
";
        assert_eq!(
            tunnel_auto_closed_in_log(manual_stop, "multicc"),
            Some(false)
        );

        // Case 4: Across midnight log rotation, falls back to previous day's log.
        let dir = temp_dir("multicc-sakura-autoclosed");
        std::fs::write(dir.join("natfrp-service.20261226.log"), startup_fail).unwrap();
        std::fs::write(
            dir.join("natfrp-service.20261227.log"),
            "2026-12-27 00:01:00 Info Tunnel/macprocn 开始加载隧道配置\n",
        )
        .unwrap();
        assert!(read_latest_tunnel_auto_closed(&dir, "multicc"));
        assert!(!read_latest_tunnel_auto_closed(&dir, "macprocn"));
        assert!(!read_latest_tunnel_auto_closed(&dir, "other_pc_tunnel"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
