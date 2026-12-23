//! 日志：一行一条、带本机时间，同时写到标准错误（MultiCC 收集）和数据目录的 keeper.log（面板「日志」读）。
//!
//! 只写描述性文字：调用方绝不能把 cookie 值或管理 token 拼进来。
//! keeper.log 超过 1 MB 就轮换成 keeper.log.1，只留一份旧的。

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_LOG_BYTES: u64 = 1024 * 1024;
pub const LOG_FILE: &str = "keeper.log";

struct Logger {
    file: Option<PathBuf>,
    write: Mutex<()>,
    throttled: Mutex<HashMap<String, (String, Instant)>>,
}

static LOGGER: OnceLock<Logger> = OnceLock::new();

/// 指定日志文件所在目录。不调用时只写标准错误。
pub fn init(data_dir: &Path) {
    let _ = LOGGER.set(Logger {
        file: Some(data_dir.join(LOG_FILE)),
        write: Mutex::new(()),
        throttled: Mutex::new(HashMap::new()),
    });
}

fn logger() -> &'static Logger {
    LOGGER.get_or_init(|| Logger {
        file: None,
        write: Mutex::new(()),
        throttled: Mutex::new(HashMap::new()),
    })
}

/// 本机时间 `YYYY-MM-DD HH:MM:SS`。
pub fn stamp() -> String {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

pub fn info(msg: &str) {
    let line = format!("[{}] {msg}\n", stamp());
    let log = logger();
    let _guard = log.write.lock().unwrap_or_else(|p| p.into_inner());
    let _ = std::io::stderr().write_all(line.as_bytes());
    if let Some(path) = &log.file {
        append(path, line.as_bytes());
    }
}

/// 同一句话别刷屏：key 下内容没变的话，间隔不到 every 就不再写。
pub fn throttled(key: &str, msg: &str, every: Duration) {
    {
        let log = logger();
        let mut map = log.throttled.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((prev, at)) = map.get(key) {
            if prev == msg && at.elapsed() < every {
                return;
            }
        }
        map.insert(key.to_string(), (msg.to_string(), Instant::now()));
    }
    info(msg);
}

fn append(path: &Path, bytes: &[u8]) {
    if std::fs::metadata(path).map(|m| m.len()).unwrap_or(0) > MAX_LOG_BYTES {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    if let Ok(mut file) = opts.open(path) {
        let _ = file.write_all(bytes);
    }
}

/// keeper.log 的最后 n 行（文件不存在时为空）。
pub fn tail(data_dir: &Path, n: usize) -> Vec<String> {
    let text = std::fs::read_to_string(data_dir.join(LOG_FILE)).unwrap_or_default();
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].iter().map(|s| s.to_string()).collect()
}

/// 把毫秒数说成「N 秒」或「N 分钟」。
pub fn ago(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 60_000 {
        format!("{} 秒", (ms + 500) / 1000)
    } else {
        format!("{} 分钟", (ms + 30_000) / 60_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ago_rounds_to_seconds_or_minutes() {
        assert_eq!(ago(0), "0 秒");
        assert_eq!(ago(14_600), "15 秒");
        assert_eq!(ago(8 * 60_000 + 10_000), "8 分钟");
        assert_eq!(ago(-5), "0 秒");
    }

    #[test]
    fn tail_reads_last_lines() {
        let dir = std::env::temp_dir().join(format!("gsk-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(LOG_FILE), "a\nb\n\nc\n").unwrap();
        assert_eq!(tail(&dir, 2), vec!["b".to_string(), "c".to_string()]);
        assert_eq!(tail(&dir, 10).len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
