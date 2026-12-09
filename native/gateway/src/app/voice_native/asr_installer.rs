//! Pure-Rust resumable downloader for local offline ASR models
//! (`~/.multicc/asr-models`), built on `multicc_core::asr_model_installer`.

use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use multicc_core::asr_model_installer::{
    response_plan, total_bytes, DownloadLock, Progress, ResponsePlan, ARTIFACTS,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

struct State {
    progress: Progress,
    active: bool,
    cancelled: bool,
    cancel_notify: Option<Arc<Notify>>,
}

pub struct AsrInstaller {
    root: PathBuf,
    state: Arc<Mutex<State>>,
}

impl AsrInstaller {
    pub fn new(home_dir: &Path) -> Self {
        let root = std::env::var("MULTICC_ASR_MODEL_DIR")
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir.join(".multicc").join("asr-models"));
        Self {
            root,
            state: Arc::new(Mutex::new(State {
                progress: Progress::default(),
                active: false,
                cancelled: false,
                cancel_notify: None,
            })),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn models_present(&self) -> bool {
        ARTIFACTS.iter().all(|artifact| {
            let path = self.root.join(artifact.relative());
            fs::metadata(&path)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
        })
    }

    pub fn status(&self) -> Value {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let p = &guard.progress;
        let state = if guard.active {
            "downloading"
        } else if self.models_present() {
            "ready"
        } else {
            p.phase
        };
        let total = if p.total > 0 { p.total } else { total_bytes() };
        let done = if state == "ready" { total } else { p.done };
        let percent = if total > 0 {
            ((done as f64 / total as f64) * 100.0)
                .clamp(0.0, 100.0)
                .round() as u64
        } else {
            0
        };
        let current_file = p
            .current
            .and_then(|idx| ARTIFACTS.get(idx))
            .map(|a| Value::String(a.file.to_string()))
            .unwrap_or(Value::Null);
        let remaining_bytes = total.saturating_sub(done);
        let eta_sec = if state == "downloading" && p.rate > 1.0 {
            Some((remaining_bytes as f64 / p.rate).ceil() as u64)
        } else {
            None
        };
        json!({
            "state": state,
            "percent": percent,
            "doneBytes": done,
            "totalBytes": total,
            "bytesPerSec": p.rate.round() as u64,
            "etaSec": eta_sec,
            "currentFile": current_file,
            "error": p.error,
            "dir": self.root.to_string_lossy(),
        })
    }

    pub fn start_download(&self, client: reqwest::Client) -> Value {
        self.start_download_with_callback(client, None)
    }

    pub fn start_download_with_callback(
        &self,
        client: reqwest::Client,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Value {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.active || self.models_present() {
                drop(guard);
                return self.status();
            }
            let notify = Arc::new(Notify::new());
            guard.active = true;
            guard.cancelled = false;
            guard.cancel_notify = Some(notify.clone());
            guard.progress.begin(crate::app::now_ms() as f64);
            let root = self.root.clone();
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                run_download(root, state, notify, client, on_done).await;
            });
        }
        self.status()
    }

    pub fn cancel_download(&self) -> (bool, Value) {
        let cancelled = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.active {
                guard.cancelled = true;
                if let Some(notify) = guard.cancel_notify.as_ref() {
                    notify.notify_waiters();
                }
                true
            } else {
                false
            }
        };
        (cancelled, self.status())
    }
}

async fn run_download(
    root: PathBuf,
    state: Arc<Mutex<State>>,
    cancel: Arc<Notify>,
    client: reqwest::Client,
    on_done: Option<Arc<dyn Fn() + Send + Sync>>,
) {
    let lock = match DownloadLock::acquire(&root, crate::app::now_ms() as f64) {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.cancel_notify = None;
            guard
                .progress
                .fail("已有另一个模型下载任务正在进行".to_string());
            return;
        }
        Err(error) => {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.cancel_notify = None;
            guard.progress.fail(format!("无法创建模型目录锁: {error}"));
            return;
        }
    };

    let result: Result<(), String> = async {
        for (index, artifact) in ARTIFACTS.iter().enumerate() {
            {
                let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.cancelled {
                    return Err("已取消下载".to_string());
                }
                guard.progress.artifact(index);
            }
            let target = root.join(artifact.relative());
            if fs::metadata(&target)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
            {
                continue;
            }
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
            }
            let part = target.with_extension(format!(
                "{}.part",
                target.extension().and_then(|s| s.to_str()).unwrap_or("bin")
            ));
            let mut last_error = String::from("下载失败");
            let mut downloaded = false;
            for url in artifact.sources() {
                match download_one(&client, &url, &part, &state, &cancel).await {
                    Ok(()) => {
                        fs::rename(&part, &target).map_err(|e| format!("写入模型文件失败: {e}"))?;
                        downloaded = true;
                        break;
                    }
                    Err(err) => {
                        if state.lock().map(|g| g.cancelled).unwrap_or(false) {
                            return Err("已取消下载".to_string());
                        }
                        last_error = err;
                    }
                }
            }
            if !downloaded {
                return Err(last_error);
            }
        }
        Ok(())
    }
    .await;

    drop(lock);
    let ready = ARTIFACTS.iter().all(|artifact| {
        let path = root.join(artifact.relative());
        fs::metadata(&path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
    });
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    guard.active = false;
    guard.cancel_notify = None;
    match result {
        Ok(()) => guard.progress.finish(crate::app::now_ms() as f64, ready),
        Err(err) => {
            if guard.cancelled {
                guard.progress = Progress::default();
            } else {
                guard.progress.fail(err);
            }
        }
    }
    drop(guard);
    if let Some(cb) = on_done {
        cb();
    }
}

async fn download_one(
    client: &reqwest::Client,
    url: &str,
    part: &Path,
    state: &Arc<Mutex<State>>,
    cancel: &Arc<Notify>,
) -> Result<(), String> {
    let have = fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    let mut req = client.get(url).timeout(Duration::from_secs(600));
    if have > 0 {
        req = req.header("Range", format!("bytes={have}-"));
    }
    let response = tokio::select! {
        _ = cancel.notified() => return Err("已取消下载".to_string()),
        res = req.send() => res.map_err(|e| format!("网络请求失败: {e}"))?,
    };
    let status = response.status().as_u16();
    let content_len = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let content_range = response
        .headers()
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let plan = response_plan(
        status,
        have,
        content_len.as_deref(),
        content_range.as_deref(),
    )?;
    let (offset, expected) = match plan {
        ResponsePlan::Complete => return Ok(()),
        ResponsePlan::Body { offset, expected } => (offset, expected),
    };
    let mut file = if offset > 0 {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(part)
            .map_err(|e| format!("打开续传文件失败: {e}"))?;
        f.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("定位续传偏移失败: {e}"))?;
        f
    } else {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(part)
            .map_err(|e| format!("创建临时文件失败: {e}"))?
    };

    let mut received = offset;
    let mut stream = response.bytes_stream();
    loop {
        let next = tokio::select! {
            _ = cancel.notified() => return Err("已取消下载".to_string()),
            item = stream.next() => item,
        };
        let Some(chunk_res) = next else {
            break;
        };
        let chunk = chunk_res.map_err(|e| format!("下载中断: {e}"))?;
        file.write_all(&chunk)
            .map_err(|e| format!("写入临时文件失败: {e}"))?;
        received = received.saturating_add(chunk.len() as u64);
        if let Ok(mut guard) = state.lock() {
            if guard.cancelled {
                return Err("已取消下载".to_string());
            }
            guard
                .progress
                .update(crate::app::now_ms() as f64, received, expected);
        }
    }
    file.flush().map_err(|e| format!("刷新文件失败: {e}"))?;
    Ok(())
}
