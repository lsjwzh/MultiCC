//! Log retention owns filesystem policy, never the external O_APPEND writer.
use serde_json::{json, Value};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

const DAY_MS: f64 = 86_400_000.0;

pub fn options(retain: f64, tail: f64) -> (f64, f64) {
    let valid = |n: f64, default| {
        if n.is_finite() && n >= 0.0 {
            n
        } else {
            default
        }
    };
    (valid(retain, 3.0), valid(tail, 5.0 * 1024.0 * 1024.0))
}

fn error(e: io::Error, syscall: &str, path: &Path) -> Value {
    let info = crate::node_fs_error::classify(&e);
    json!({"message": format!("{}: {}, {} '{}'", info.code, info.description, syscall, path.display()),
        "code": info.code, "errno": info.errno, "syscall": syscall, "path": path.to_string_lossy()})
}

fn timestamp(line: &[u8]) -> Option<f64> {
    static PATTERN: OnceLock<regex::bytes::Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        regex::bytes::Regex::new(r#"^\{"ts":"([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z)""#).unwrap()
    });
    let capture = pattern.captures(&line[..line.len().min(48)])?;
    crate::http_send::parse_http_date(std::str::from_utf8(capture.get(1)?.as_bytes()).ok()?)
}

fn keep_from(file: &Path, size: u64, tail: f64, cutoff: f64) -> Result<u64, Value> {
    // Buffer.allocUnsafe and positional reads truncate fractional byte counts.
    let window = (size as f64).min(tail.max(1.0));
    if size == 0 {
        return Ok(0);
    }
    let from = size as f64 - window;
    let mut input = File::open(file).map_err(|e| error(e, "open", file))?;
    input
        .seek(SeekFrom::Start(from as u64))
        .map_err(|e| error(e, "read", file))?;
    let mut buf = vec![0; window as usize];
    let mut filled = 0;
    while filled < buf.len() {
        let n = input
            .read(&mut buf[filled..])
            .map_err(|e| error(e, "read", file))?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    buf.truncate(filled);
    let mut start = 0;
    let mut last = 0;
    let mut saw_timestamp = false;
    while start < buf.len() {
        let newline = buf[start..]
            .iter()
            .position(|b| *b == b'\n')
            .map(|n| n + start);
        let end = newline.unwrap_or(buf.len());
        last = start;
        if let Some(at) = timestamp(&buf[start..end]) {
            saw_timestamp = true;
            if at >= cutoff {
                return Ok(from as u64 + start as u64);
            }
        }
        match newline {
            Some(n) => start = n + 1,
            None => break,
        }
    }
    Ok(from as u64 + if saw_timestamp { last as u64 } else { 0 })
}

fn trim(file: &Path, size: u64, start: u64) -> Result<(), Value> {
    let tmp = file.with_file_name(format!(
        "{}.housekeep.tmp",
        file.file_name().unwrap().to_string_lossy()
    ));
    // Finish and fsync the recovery tail BEFORE touching the original inode.
    // As in the frozen implementation, a copy failure leaves that temp behind.
    let mut input = File::open(file).map_err(|e| error(e, "open", file))?;
    let mut output = File::create(&tmp).map_err(|e| error(e, "open", &tmp))?;
    input
        .seek(SeekFrom::Start(start))
        .map_err(|e| error(e, "read", file))?;
    let mut remaining = size - start;
    let mut buf = vec![0; (1024 * 1024).min(remaining.max(1)) as usize];
    while remaining > 0 {
        let length = buf.len().min(remaining as usize);
        let n = input
            .read(&mut buf[..length])
            .map_err(|e| error(e, "read", file))?;
        if n == 0 {
            break;
        }
        output
            .write_all(&buf[..n])
            .map_err(|e| error(e, "write", &tmp))?;
        remaining -= n as u64;
    }
    output.sync_all().map_err(|e| error(e, "fsync", &tmp))?;
    drop(output);
    drop(input);
    let result = (|| {
        let tail = fs::read(&tmp).map_err(|e| error(e, "open", &tmp))?;
        let target = OpenOptions::new()
            .read(true)
            .write(true)
            .open(file)
            .map_err(|e| error(e, "open", file))?;
        target.set_len(0).map_err(|e| error(e, "ftruncate", file))?;
        if !tail.is_empty() {
            // One positional write, matching copytruncate's append race tradeoff.
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileExt;
                target
                    .write_at(&tail, 0)
                    .map_err(|e| error(e, "write", file))?;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileExt;
                target
                    .seek_write(&tail, 0)
                    .map_err(|e| error(e, "write", file))?;
            }
        }
        target.sync_all().map_err(|e| error(e, "fsync", file))
    })();
    match fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(error(e, "unlink", &tmp)),
        _ => {}
    }
    result
}

pub fn sweep(dir: &str, retain: f64, tail: f64, at: f64, active: &[String]) -> Value {
    // The old synchronous sweep could not overlap another sweep. Keep that
    // filesystem exclusion on workers (including separate factory instances).
    static SWEEP: Mutex<()> = Mutex::new(());
    let _guard = SWEEP.lock().unwrap_or_else(|e| e.into_inner());
    let mut summary = json!({"logsDir": dir, "retainDays": retain, "keptTailBytes": tail,
        "truncated": [], "deleted": [], "dirsRemoved": [], "errors": []});
    let root = Path::new(dir);
    let entries = match fs::read_dir(root).and_then(|r| r.collect::<io::Result<Vec<_>>>()) {
        Ok(mut entries) => {
            entries.sort_by_key(|e| e.file_name());
            entries
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return json!({"summary": summary}),
        Err(e) => return json!({"error": error(e, "scandir", root)}),
    };
    for entry in entries {
        let name = entry.file_name().to_string_lossy().into_owned();
        let file = root.join(&name);
        let result = (|| -> Result<(), Value> {
            let kind = entry.file_type().map_err(|e| error(e, "lstat", &file))?;
            if !((kind.is_dir() && name.starts_with("restart-"))
                || (kind.is_file() && name.ends_with(".log")))
            {
                return Ok(());
            }
            let stat = fs::metadata(&file).map_err(|e| error(e, "stat", &file))?;
            let modified = stat.modified().map_err(|e| error(e, "stat", &file))?;
            let mtime = match modified.duration_since(UNIX_EPOCH) {
                Ok(t) => t.as_secs_f64() * 1000.0,
                Err(e) => -e.duration().as_secs_f64() * 1000.0,
            };
            let age = at - mtime;
            if kind.is_dir() {
                if age <= retain * DAY_MS {
                    return Ok(());
                }
                match fs::remove_dir_all(&file) {
                    Err(e) if e.kind() != io::ErrorKind::NotFound => {
                        return Err(error(e, "rmdir", &file))
                    }
                    _ => {}
                }
                summary["dirsRemoved"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"dir": name, "ageDays": (age / DAY_MS).floor()}));
            } else if active.contains(&name) {
                let start = keep_from(&file, stat.len(), tail, at - retain * DAY_MS)?;
                if start > 0 {
                    trim(&file, stat.len(), start)?;
                    summary["truncated"].as_array_mut().unwrap().push(
                        json!({"file": name, "before": stat.len(), "after": stat.len() - start}),
                    );
                }
            } else if age > retain * DAY_MS {
                fs::remove_file(&file).map_err(|e| error(e, "unlink", &file))?;
                summary["deleted"].as_array_mut().unwrap().push(
                    json!({"file": name, "bytes": stat.len(), "ageDays": (age / DAY_MS).floor()}),
                );
            }
            Ok(())
        })();
        if let Err(e) = result {
            summary["errors"]
                .as_array_mut()
                .unwrap()
                .push(json!({"file": name, "error": e["message"]}));
        }
    }
    let deleted: Vec<String> = summary["deleted"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            format!(
                "{}({}d,{}B)",
                v["file"].as_str().unwrap(),
                crate::js::number::number_to_string(v["ageDays"].as_f64().unwrap_or(f64::NAN)),
                v["bytes"]
            )
        })
        .collect();
    let dirs: Vec<String> = summary["dirsRemoved"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            format!(
                "{}({}d)",
                v["dir"].as_str().unwrap(),
                crate::js::number::number_to_string(v["ageDays"].as_f64().unwrap_or(f64::NAN))
            )
        })
        .collect();
    let mut info =
        json!({"truncated": summary["truncated"], "deleted": deleted, "dirsRemoved": dirs});
    let count = summary["errors"].as_array().unwrap().len();
    if count > 0 {
        info["errors"] = json!(count);
    }
    json!({"summary": summary, "info": info})
}
