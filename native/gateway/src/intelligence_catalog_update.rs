//! 网关负责模型智能水平表的 GitHub 远程同步与本地缓存管理。
//!
//! 同步策略：
//! * 服务就绪前优先读取 `<data_root>/catalogs/model-intelligence.json` 与用户本地覆盖文件
//!   `model-intelligence-overrides.json`，无缓存或损坏时回退到随包内置快照；
//! * 后台每 6 小时检查更新（失败 15 分钟重试），支持 GitHub Raw 与 jsDelivr 双源容灾；
//! * `revision` 严格单调递增 + 文件锁 + 原子落盘；用户 overrides 独立存放，永不被远端覆盖。
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use multicc_core::intelligence_catalog::{self, LocalOverrides};
use serde_json::{json, Value};
use url::Url;

use crate::{
    app::App,
    outbound::{Outbound, Request},
};

pub const PRIMARY_SOURCE: &str =
    "https://raw.githubusercontent.com/lsjwzh/MultiCC/main/native/core/src/model_intelligence.json";
pub const FALLBACK_SOURCE: &str =
    "https://cdn.jsdelivr.net/gh/lsjwzh/MultiCC@main/native/core/src/model_intelligence.json";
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

pub fn catalog_root(app: &App) -> PathBuf {
    if app.data_root == app.package_root {
        app.home_dir.join(".multicc")
    } else {
        app.data_root.clone()
    }
}

pub fn catalog_file(app: &App) -> PathBuf {
    catalog_root(app).join("catalogs/model-intelligence.json")
}

pub fn overrides_file(app: &App) -> PathBuf {
    catalog_root(app).join("catalogs/model-intelligence-overrides.json")
}

fn candidate_sources() -> Vec<Url> {
    if let Ok(custom) = std::env::var("MULTICC_INTELLIGENCE_CATALOG_URL") {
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

/// 从单个 URL 拉取并安装更高 revision 的智能水平表。返回 `Ok(true)` 表示有更新。
pub async fn refresh_from(
    outbound: &Outbound,
    file: PathBuf,
    source: Url,
) -> Result<bool, String> {
    let mut request = Request::get(source, Duration::from_secs(10));
    request.max_body = Some(intelligence_catalog::MAX_BYTES);
    request.headers.push((
        "Accept".to_string(),
        "application/json".to_string(),
    ));
    let reply = outbound.send(request).await.map_err(|e| e.message())?;
    if reply.status != 200 {
        return Err(format!("HTTP {}", reply.status));
    }
    tokio::task::spawn_blocking(move || intelligence_catalog::install(&file, &reply.body))
        .await
        .map_err(|e| e.to_string())?
}

/// 按主源 → 备源依次尝试拉取更新，并记录同步状态。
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

pub async fn refresh_now(app: &App) -> (u16, Value) {
    let file = catalog_file(app);
    let sources = candidate_sources();
    match refresh_any(&app.outbound, file, &sources).await {
        Ok((updated, source_url)) => {
            let mut body = status_payload(false);
            body["updated"] = json!(updated);
            body["syncedFrom"] = json!(source_url);
            (200, body)
        }
        Err(error) => {
            let mut body = status_payload(false);
            body["ok"] = json!(false);
            body["error"] = json!(error);
            body["code"] = json!("intelligence_catalog_sync_failed");
            (200, body)
        }
    }
}

pub fn status_payload(include_models: bool) -> Value {
    let snap = intelligence_catalog::snapshot();
    let overrides = intelligence_catalog::overrides_snapshot();
    let st = status_lock().read().map(|g| g.clone()).unwrap_or_default();
    let mut out = json!({
        "ok": true,
        "schemaVersion": snap.schema_version,
        "revision": snap.revision,
        "updatedAt": snap.updated_at,
        "source": intelligence_catalog::active_source(),
        "modelCount": snap.models.len(),
        "overrideCount": overrides.models.len(),
        "lastCheckedAt": st.last_checked_at,
        "lastSyncedAt": st.last_synced_at,
        "lastSourceUrl": st.last_source_url,
        "lastError": st.last_error,
        "remoteSources": [PRIMARY_SOURCE, FALLBACK_SOURCE],
    });
    if include_models {
        out["models"] = serde_json::to_value(&snap.models).unwrap_or(Value::Null);
        out["overrides"] = serde_json::to_value(&overrides.models).unwrap_or(Value::Null);
        out["defaults"] = serde_json::to_value(&snap.defaults).unwrap_or(Value::Null);
    }
    out
}

pub fn save_overrides_request(app: &App, body: &Value) -> (u16, Value) {
    let models_value = match body.get("models") {
        Some(v) => v.clone(),
        None => {
            return (
                400,
                json!({
                    "ok": false,
                    "error": "overrides 缺少 models 对象",
                    "code": "invalid_intelligence_overrides"
                }),
            )
        }
    };
    let parsed: LocalOverrides = match serde_json::from_value(json!({
        "version": 1,
        "models": models_value,
    })) {
        Ok(v) => v,
        Err(err) => {
            return (
                400,
                json!({
                    "ok": false,
                    "error": format!("本地智能覆盖表格式无效：{err}"),
                    "code": "invalid_intelligence_overrides"
                }),
            )
        }
    };
    let file = overrides_file(app);
    match intelligence_catalog::save_overrides(&file, parsed) {
        Ok(saved) => (
            200,
            json!({
                "ok": true,
                "overrideCount": saved.models.len(),
                "overrides": saved.models,
            }),
        ),
        Err(err) => (
            400,
            json!({
                "ok": false,
                "error": err,
                "code": "invalid_intelligence_overrides"
            }),
        ),
    }
}

pub(crate) async fn start(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    let file = catalog_file(&app);
    let overrides = overrides_file(&app);
    let cached = file.clone();
    let cached_overrides = overrides.clone();
    // 服务就绪前先从本地缓存加载，保证离线与冷启动瞬间可用。
    if let Ok(Err(reason)) =
        tokio::task::spawn_blocking(move || intelligence_catalog::reload(&cached)).await
    {
        eprintln!("[multicc] 模型智能水平表缓存不可用：{reason}");
    }
    if let Ok(Err(reason)) = tokio::task::spawn_blocking(move || {
        intelligence_catalog::reload_overrides(&cached_overrides)
    })
    .await
    {
        eprintln!("[multicc] 本地模型智能覆盖表不可用：{reason}");
    }
    tokio::spawn(async move {
        let sources = candidate_sources();
        loop {
            let delay = match refresh_any(&app.outbound, file.clone(), &sources).await {
                Ok(_) => CHECK_INTERVAL,
                Err(error) => {
                    eprintln!("[multicc] 模型智能水平表同步失败，继续使用本地版本：{error}");
                    RETRY_INTERVAL
                }
            };
            tokio::time::sleep(delay).await;
        }
    })
}
