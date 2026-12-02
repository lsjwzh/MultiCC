//! 网关负责任务评估多语言规则表的 GitHub 远程同步与本地缓存管理。
//!
//! 与模型智能水平表同步机制一致：启动优先读本地缓存，后台每 6 小时从 GitHub Raw / jsDelivr
//! 双源拉取更新，校验 `schemaVersion` 与单调 `revision` 后原子落盘。
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use multicc_core::task_eval_rules;
use serde_json::{json, Value};
use url::Url;

use crate::{
    app::App,
    outbound::{Outbound, Request},
};

pub const PRIMARY_SOURCE: &str =
    "https://raw.githubusercontent.com/lsjwzh/MultiCC/main/native/core/src/task_eval_rules.json";
pub const FALLBACK_SOURCE: &str =
    "https://cdn.jsdelivr.net/gh/lsjwzh/MultiCC@main/native/core/src/task_eval_rules.json";
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Debug, Default)]
struct SyncStatus {
    last_checked_at: Option<u64>,
    last_synced_at: Option<u64>,
    last_source_url: Option<String>,
    last_error: Option<String>,
}

static STATUS: OnceLock<RwLock<SyncStatus>> = OnceLock::new();

fn status_lock() -> &'static RwLock<SyncStatus> {
    STATUS.get_or_init(|| RwLock::new(SyncStatus::default()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn rules_file(app: &App) -> PathBuf {
    crate::intelligence_catalog_update::catalog_root(app).join("catalogs/task-eval-rules.json")
}

fn candidate_sources() -> Vec<Url> {
    if let Ok(custom) = std::env::var("MULTICC_TASK_EVAL_RULES_URL") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            if let Ok(url) = Url::parse(trimmed) {
                return vec![url];
            }
        }
    }
    [PRIMARY_SOURCE, FALLBACK_SOURCE]
        .into_iter()
        .filter_map(|raw| Url::parse(raw).ok())
        .collect()
}

pub async fn refresh_from(
    outbound: &Outbound,
    file: PathBuf,
    source: Url,
) -> Result<bool, String> {
    let mut request = Request::get(source, Duration::from_secs(10));
    request.max_body = Some(task_eval_rules::MAX_BYTES);
    request
        .headers
        .push(("Accept".to_string(), "application/json".to_string()));
    let reply = outbound.send(request).await.map_err(|e| e.message())?;
    if reply.status != 200 {
        return Err(format!("HTTP {}", reply.status));
    }
    tokio::task::spawn_blocking(move || task_eval_rules::install(&file, &reply.body))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn refresh_any(
    outbound: &Outbound,
    file: PathBuf,
    sources: &[Url],
) -> Result<(bool, String), String> {
    let checked = now_ms();
    let mut last_err = String::from("没有可用的远程源");
    for source in sources {
        match refresh_from(outbound, file.clone(), source.clone()).await {
            Ok(updated) => {
                let url_str = source.to_string();
                if let Ok(mut st) = status_lock().write() {
                    st.last_checked_at = Some(checked);
                    st.last_synced_at = Some(checked);
                    st.last_source_url = Some(url_str.clone());
                    st.last_error = None;
                }
                return Ok((updated, url_str));
            }
            Err(err) => {
                last_err = format!("{source}: {err}");
            }
        }
    }
    if let Ok(mut st) = status_lock().write() {
        st.last_checked_at = Some(checked);
        st.last_error = Some(last_err.clone());
    }
    Err(last_err)
}

pub fn status_payload() -> Value {
    let snap = task_eval_rules::snapshot();
    let st = status_lock().read().map(|g| g.clone()).unwrap_or_default();
    let langs: Vec<&String> = snap.languages.keys().collect();
    json!({
        "ok": true,
        "schemaVersion": snap.schema_version,
        "revision": snap.revision,
        "updatedAt": snap.updated_at,
        "source": task_eval_rules::active_source(),
        "languages": langs,
        "lastCheckedAt": st.last_checked_at,
        "lastSyncedAt": st.last_synced_at,
        "lastSourceUrl": st.last_source_url,
        "lastError": st.last_error,
        "remoteSources": [PRIMARY_SOURCE, FALLBACK_SOURCE],
    })
}

pub async fn refresh_now(app: &App) -> (u16, Value) {
    let file = rules_file(app);
    let sources = candidate_sources();
    match refresh_any(&app.outbound, file, &sources).await {
        Ok((updated, source_url)) => {
            let mut body = status_payload();
            body["updated"] = json!(updated);
            body["syncedFrom"] = json!(source_url);
            (200, body)
        }
        Err(error) => {
            let mut body = status_payload();
            body["ok"] = json!(false);
            body["error"] = json!(error);
            body["code"] = json!("task_eval_rules_sync_failed");
            (200, body)
        }
    }
}

pub(crate) async fn start(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    let file = rules_file(&app);
    let cached = file.clone();
    if let Ok(Err(reason)) =
        tokio::task::spawn_blocking(move || task_eval_rules::reload(&cached)).await
    {
        eprintln!("[multicc] 任务评估规则表缓存不可用：{reason}");
    }
    tokio::spawn(async move {
        let sources = candidate_sources();
        loop {
            let delay = match refresh_any(&app.outbound, file.clone(), &sources).await {
                Ok(_) => CHECK_INTERVAL,
                Err(error) => {
                    eprintln!("[multicc] 任务评估规则表同步失败，继续使用本地版本：{error}");
                    RETRY_INTERVAL
                }
            };
            tokio::time::sleep(delay).await;
        }
    })
}
