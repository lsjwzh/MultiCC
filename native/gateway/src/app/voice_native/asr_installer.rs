//! Pure-Rust resumable downloader for local offline ASR models
//! (`~/.multicc/asr-models`), built on `multicc_core::asr_model_installer`.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use multicc_core::asr_model_installer::{
    default_model, response_plan, DownloadLock, LocalAsrModelSpec, Progress, ResponsePlan, MODELS,
};
use serde_json::{json, Value};
use tokio::sync::Notify;

struct State {
    progress: Progress,
    active: bool,
    active_model: Option<&'static LocalAsrModelSpec>,
    last_errors: BTreeMap<&'static str, String>,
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
                active_model: None,
                last_errors: BTreeMap::new(),
                cancelled: false,
                cancel_notify: None,
            })),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn models_present(&self) -> bool {
        self.models_present_for(default_model())
    }

    pub fn models_present_for(&self, model: &LocalAsrModelSpec) -> bool {
        model.artifacts.iter().all(|artifact| {
            let path = self.root.join(artifact.relative());
            fs::metadata(&path)
                .map(|m| m.is_file() && m.len() > 0)
                .unwrap_or(false)
        })
    }

    pub fn status(&self) -> Value {
        self.status_for(default_model())
    }

    pub fn status_for(&self, selected_model: &'static LocalAsrModelSpec) -> Value {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let p = &guard.progress;
        let downloading_model = if guard.active {
            guard.active_model
        } else {
            None
        };

        let models_json: Vec<Value> = MODELS
            .iter()
            .map(|m| {
                let installed = self.models_present_for(m);
                let is_downloading = downloading_model.is_some_and(|dm| dm.id == m.id);
                let last_err = if installed {
                    None
                } else {
                    guard.last_errors.get(m.id).cloned()
                };
                let state = if is_downloading {
                    "downloading"
                } else if installed {
                    "ready"
                } else if last_err.is_some() {
                    "failed"
                } else {
                    "missing"
                };
                let total = if is_downloading && p.total > 0 {
                    p.total
                } else {
                    m.total_bytes()
                };
                let done = if is_downloading {
                    p.done
                } else if installed {
                    total
                } else {
                    0
                };
                let percent = if total > 0 {
                    ((done as f64 / total as f64) * 100.0)
                        .clamp(0.0, 100.0)
                        .round() as u64
                } else {
                    0
                };
                let current_file = if is_downloading {
                    p.current_file()
                        .map(|f| Value::String(f.to_string()))
                        .unwrap_or(Value::Null)
                } else {
                    Value::Null
                };
                let remaining = total.saturating_sub(done);
                let eta_sec = if is_downloading && p.rate > 1.0 {
                    Some((remaining as f64 / p.rate).ceil() as u64)
                } else {
                    None
                };
                json!({
                    "id": m.id,
                    "dir": m.dir,
                    "kind": m.kind.as_str(),
                    "isDefault": m.is_default,
                    "installed": installed,
                    "active": m.id == selected_model.id,
                    "state": state,
                    "percent": percent,
                    "doneBytes": done,
                    "totalBytes": total,
                    "bytesPerSec": if is_downloading { p.rate.round() as u64 } else { 0 },
                    "etaSec": eta_sec,
                    "currentFile": current_file,
                    "error": last_err,
                })
            })
            .collect();

        // Top-level fields stay backwards-compatible with existing readiness/UI consumers:
        // when any download is active, report its live progress; otherwise report the
        // currently selected local model's state.
        let focus = downloading_model.unwrap_or(selected_model);
        let focus_installed = self.models_present_for(focus);
        let focus_error = if focus_installed || downloading_model.is_some() {
            None
        } else {
            guard.last_errors.get(focus.id).cloned()
        };
        let state = if downloading_model.is_some() {
            "downloading"
        } else if focus_installed {
            "ready"
        } else if focus_error.is_some() {
            "failed"
        } else {
            "missing"
        };
        let total = if downloading_model.is_some() && p.total > 0 {
            p.total
        } else {
            focus.total_bytes()
        };
        let done = if downloading_model.is_some() {
            p.done
        } else if state == "ready" {
            total
        } else {
            0
        };
        let percent = if total > 0 {
            ((done as f64 / total as f64) * 100.0)
                .clamp(0.0, 100.0)
                .round() as u64
        } else {
            0
        };
        let current_file = if downloading_model.is_some() {
            p.current_file()
                .map(|f| Value::String(f.to_string()))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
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
            "bytesPerSec": if downloading_model.is_some() { p.rate.round() as u64 } else { 0 },
            "etaSec": eta_sec,
            "currentFile": current_file,
            "error": focus_error,
            "dir": self.root.to_string_lossy(),
            "activeModel": selected_model.id,
            "downloadingModel": downloading_model.map(|m| m.id),
            "models": models_json,
        })
    }

    pub fn start_download(&self, client: reqwest::Client) -> Value {
        self.start_download_for_model(default_model(), default_model(), client, None)
    }

    pub fn start_download_with_callback(
        &self,
        client: reqwest::Client,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Value {
        self.start_download_for_model(default_model(), default_model(), client, on_done)
    }

    pub fn start_download_for_model(
        &self,
        target_model: &'static LocalAsrModelSpec,
        selected_model: &'static LocalAsrModelSpec,
        client: reqwest::Client,
        on_done: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Value {
        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.active || self.models_present_for(target_model) {
                drop(guard);
                return self.status_for(selected_model);
            }
            let notify = Arc::new(Notify::new());
            guard.active = true;
            guard.active_model = Some(target_model);
            guard.last_errors.remove(target_model.id);
            guard.cancelled = false;
            guard.cancel_notify = Some(notify.clone());
            guard
                .progress
                .begin_for(crate::app::now_ms() as f64, target_model);
            let root = self.root.clone();
            let state = Arc::clone(&self.state);
            tokio::spawn(async move {
                run_download(root, target_model, state, notify, client, on_done).await;
            });
        }
        self.status_for(selected_model)
    }

    pub fn cancel_download(&self) -> (bool, Value) {
        self.cancel_download_for(default_model())
    }

    pub fn cancel_download_for(&self, selected_model: &'static LocalAsrModelSpec) -> (bool, Value) {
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
        (cancelled, self.status_for(selected_model))
    }
}

async fn run_download(
    root: PathBuf,
    model: &'static LocalAsrModelSpec,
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
            guard.active_model = None;
            guard.cancel_notify = None;
            let msg = "已有另一个模型下载任务正在进行".to_string();
            guard.last_errors.insert(model.id, msg.clone());
            guard.progress.fail(msg);
            return;
        }
        Err(error) => {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            guard.active = false;
            guard.active_model = None;
            guard.cancel_notify = None;
            let msg = format!("无法创建模型目录锁: {error}");
            guard.last_errors.insert(model.id, msg.clone());
            guard.progress.fail(msg);
            return;
        }
    };

    let result: Result<(), String> = async {
        for (index, artifact) in model.artifacts.iter().enumerate() {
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
    let ready = model.artifacts.iter().all(|artifact| {
        let path = root.join(artifact.relative());
        fs::metadata(&path)
            .map(|m| m.is_file() && m.len() > 0)
            .unwrap_or(false)
    });
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    guard.active = false;
    guard.active_model = None;
    guard.cancel_notify = None;
    match result {
        Ok(()) => {
            if ready {
                guard.last_errors.remove(model.id);
            } else {
                guard
                    .last_errors
                    .insert(model.id, "下载完成但模型文件校验失败".to_string());
            }
            guard.progress.finish(crate::app::now_ms() as f64, ready);
        }
        Err(err) => {
            if guard.cancelled {
                guard.last_errors.remove(model.id);
                guard.progress = Progress::for_model(model);
            } else {
                guard.last_errors.insert(model.id, err.clone());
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
