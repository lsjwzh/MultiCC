//! Inspect only modified/untracked Git files, falling back to a bounded tree
//! walk for ordinary directories. All filesystem enumeration runs off-thread.
use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

struct Scan {
    deadline: Instant,
    files: u64,
    bytes: u64,
}
impl Scan {
    fn count(&mut self, bytes: u64) -> Option<&'static str> {
        self.files += 1;
        self.bytes = self.bytes.saturating_add(bytes);
        if self.files > 50000 {
            Some("too-many-files")
        } else if self.bytes > 2 * 1024 * 1024 * 1024 {
            Some("too-large")
        } else {
            None
        }
    }
    fn expired(&self) -> bool {
        Instant::now() > self.deadline
    }
    fn git(&mut self, dir: &Path, records: &str) -> Option<&'static str> {
        for rel in records.split('\0').filter(|s| !s.is_empty()) {
            if self.expired() {
                return Some("scan-timeout");
            }
            if let Ok(st) = fs::metadata(dir.join(rel)) {
                if st.is_file() {
                    if let Some(reason) = self.count(st.len()) {
                        return Some(reason);
                    }
                }
            }
        }
        None
    }
    fn walk(&mut self, dir: PathBuf, worktrees: &str) -> Option<&'static str> {
        let mut dirs = vec![dir];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for item in entries.flatten() {
                if self.expired() {
                    return Some("scan-timeout");
                }
                if item.file_name() == ".git" || item.file_name() == worktrees {
                    continue;
                }
                let Ok(kind) = item.file_type() else { continue };
                if kind.is_dir() {
                    let child = item.path();
                    if !child.join(".git").exists() {
                        dirs.push(child);
                    }
                } else if kind.is_file() {
                    if let Some(reason) = self.count(item.metadata().map(|s| s.len()).unwrap_or(0))
                    {
                        return Some(reason);
                    }
                }
            }
        }
        None
    }
}
pub struct DirectoryScan {
    dir: PathBuf,
    records: Option<String>,
    worktrees: String,
}
impl Task for DirectoryScan {
    type Output = Option<String>;
    type JsValue = Option<String>;
    fn compute(&mut self) -> Result<Self::Output> {
        let mut scan = Scan {
            deadline: Instant::now() + Duration::from_secs(3),
            files: 0,
            bytes: 0,
        };
        Ok(match &self.records {
            Some(records) => scan.git(&self.dir, records),
            None => scan.walk(self.dir.clone(), &self.worktrees),
        }
        .map(str::to_owned))
    }
    fn resolve(&mut self, _: Env, value: Self::Output) -> Result<Self::JsValue> {
        Ok(value)
    }
}
#[napi]
pub fn scan_directory_suitability(
    dir: String,
    worktrees: String,
    records: Option<String>,
) -> AsyncTask<DirectoryScan> {
    AsyncTask::new(DirectoryScan {
        dir: PathBuf::from(dir),
        records,
        worktrees,
    })
}
