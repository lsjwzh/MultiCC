//! The standalone daemon verifies the same signed catalog and imports the existing cache.
use super::discovery::{self, install_id, items};
use crate::app::App;
use multicc_core::plugin_routes::catalog::{self, API_VERSION, KEY_ID, KEY_SPKI, SOURCES};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use url::Url;

mod view;

const INDEX_LIMIT: usize = 4 * 1024 * 1024;
const SIGNATURE_LIMIT: usize = 16 * 1024;
pub(super) const ASSET_LIMIT: usize = 256 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct Cache {
    refresh: tokio::sync::Mutex<()>,
    error: std::sync::Mutex<Value>,
}

struct Sources {
    urls: Vec<Url>,
    local: Option<(Url, String)>,
}

fn loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
        && url.username().is_empty()
        && url.password().is_none()
}

impl Sources {
    fn from_env() -> Self {
        let custom = std::env::var("MULTICC_PLUGIN_CATALOG_URL")
            .ok()
            .and_then(|s| Url::parse(s.trim()).ok())
            .filter(|u| u.scheme() == "https" || u.scheme() == "http" && loopback(u));
        let local = custom.as_ref().filter(|u| loopback(u)).and_then(|url| {
            let key = std::env::var("MULTICC_PLUGIN_CATALOG_LOCAL_KEY").ok()?;
            Some((url.clone(), key.trim().to_owned()))
        });
        let urls = custom
            .into_iter()
            .chain(SOURCES.iter().filter_map(|s| Url::parse(s).ok()))
            .collect();
        Self { urls, local }
    }

    fn local_source(&self, url: &Url) -> bool {
        self.local
            .as_ref()
            .is_some_and(|(origin, _)| loopback(url) && url.origin() == origin.origin())
    }
}

fn timestamp() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn date(value: &Value) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    let text = value.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text).ok().or_else(|| {
        let day = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
        Some(day.and_hms_opt(0, 0, 0)?.and_utc().fixed_offset())
    })
}

#[derive(Clone)]
pub(super) struct Asset {
    pub version: String,
    pub url: Url,
    pub sha256: String,
    pub size: usize,
    pub local: bool,
}

#[derive(Clone)]
pub(super) struct Candidate {
    pub asset: Asset,
    pub dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Dependency {
    pub id: String,
    pub version: String,
    pub required: bool,
}

pub(super) fn parse_dependencies(value: &Value) -> Option<Vec<Dependency>> {
    if value.is_null() {
        return Some(Vec::new());
    }
    value
        .as_array()?
        .iter()
        .map(|dependency| {
            let id = dependency["id"].as_str().filter(|id| install_id(id))?;
            let version = dependency["version"].as_str()?.trim();
            if catalog::terms(version).is_none() {
                return None;
            }
            let required = if dependency["required"].is_null() {
                true
            } else {
                dependency["required"].as_bool()?
            };
            Some(Dependency {
                id: id.to_owned(),
                version: version.to_owned(),
                required,
            })
        })
        .collect()
}

pub(super) fn satisfies(version: &str, range: &str) -> bool {
    catalog::satisfies(version, range)
}

fn asset(version: &str, value: &Value, local: bool, sources: &Sources) -> Option<Asset> {
    let url = Url::parse(value["url"].as_str()?).ok()?;
    let sha256 = value["sha256"].as_str()?;
    let size = usize::try_from(value["size"].as_u64()?).ok()?;
    let github = url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(
            url.host_str(),
            Some("github.com" | "objects.githubusercontent.com")
        );
    let local = local && sources.local_source(&url);
    (size > 0
        && sha256.len() == 64
        && sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && (github || local))
        .then(|| Asset {
            version: version.to_owned(),
            url,
            sha256: sha256.to_owned(),
            size,
            local,
        })
}

struct Snapshot {
    index: Value,
    source: Value,
    fetched_at: Value,
    local: bool,
}

fn accepted(body: &[u8], sig: &[u8], meta: &Value, sources: &Sources) -> Result<Snapshot, String> {
    if body.len() > INDEX_LIMIT || sig.len() > SIGNATURE_LIMIT {
        return Err("catalog exceeds size limit".into());
    }
    let envelope: Value = serde_json::from_slice(sig).map_err(|_| "signature file is not JSON")?;
    let source = meta["source"].as_str().and_then(|s| Url::parse(s).ok());
    let (key, local) = match envelope["keyId"].as_str() {
        Some(KEY_ID) => (KEY_SPKI, false),
        Some("local") if source.as_ref().is_some_and(|u| sources.local_source(u)) => {
            (sources.local.as_ref().unwrap().1.as_str(), true)
        }
        _ => return Err("catalog signature key is not trusted".into()),
    };
    catalog::verify(body, envelope["signature"].as_str().unwrap_or(""), key)?;
    let mut index: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if index["schema"] != 1 || date(&index["updatedAt"]).is_none() {
        return Err("unsupported catalog schema or invalid updatedAt".into());
    }
    let mut seen = HashSet::new();
    let rows = index
        .get_mut("plugins")
        .and_then(Value::as_array_mut)
        .ok_or("catalog plugins must be an array")?;
    rows.retain_mut(|row| {
        let Some(id) = row["id"]
            .as_str()
            .filter(|id| install_id(id))
            .map(str::to_owned)
        else {
            return false;
        };
        match row["distribution"].as_str() {
            Some("builtin") => {
                if !row["builtinSince"].is_null()
                    && row["builtinSince"]
                        .as_str()
                        .and_then(catalog::parse_version)
                        .is_none()
                {
                    return false;
                }
            }
            Some("optional") => {
                let latest = row["latest"].clone();
                let Some(releases) = row.get_mut("releases").and_then(Value::as_array_mut) else {
                    return false;
                };
                if releases.is_empty()
                    || (!latest.is_null() && !releases.iter().any(|r| r["version"] == latest))
                    || releases.iter().any(|r| {
                        let Some(version) = r["version"]
                            .as_str()
                            .filter(|v| catalog::parse_version(v).is_some())
                        else {
                            return true;
                        };
                        if parse_dependencies(&r["dependencies"]).is_none_or(|dependencies| {
                            dependencies.iter().any(|dependency| dependency.id == id)
                        }) {
                            return true;
                        }
                        match &r["assets"] {
                            Value::Null => false,
                            Value::Object(map) => map.iter().any(|(platform, a)| {
                                !matches!(
                                    platform.split_once('-'),
                                    Some(("darwin" | "linux" | "win32", "arm64" | "x64"))
                                ) || asset(version, a, local, sources).is_none()
                            }),
                            _ => true,
                        }
                    })
                {
                    return false;
                }
                releases.sort_by(|a, b| {
                    catalog::compare(
                        b["version"].as_str().unwrap(),
                        a["version"].as_str().unwrap(),
                    )
                    .partial_cmp(&0.)
                    .unwrap_or(std::cmp::Ordering::Equal)
                });
            }
            _ => return false,
        }
        seen.insert(id)
    });
    let ids: HashSet<String> = rows
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    rows.retain(|row| {
        row["distribution"] == "builtin"
            || items(&row["releases"]).iter().all(|release| {
                parse_dependencies(&release["dependencies"]).is_some_and(|dependencies| {
                    dependencies
                        .iter()
                        .all(|dependency| ids.contains(&dependency.id))
                })
            })
    });
    Ok(Snapshot {
        index,
        source: meta["source"].clone(),
        fetched_at: meta["fetchedAt"].clone(),
        local,
    })
}

fn bounded_read(path: &Path, limit: usize) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "catalog exceeds size limit",
        ));
    }
    Ok(bytes)
}

fn load(dir: &Path, sources: &Sources) -> Option<Snapshot> {
    // Rust publishes the bytes, signature and metadata together. Earlier installations
    // supplied the same bytes in three files, so read those when the new cache is absent.
    let path = dir.join("snapshot.json");
    match bounded_read(&path, 8 * INDEX_LIMIT) {
        Ok(bytes) => {
            let cache: Value = serde_json::from_slice(&bytes).ok()?;
            accepted(
                cache["body"].as_str()?.as_bytes(),
                cache["signature"].as_str()?.as_bytes(),
                &cache,
                sources,
            )
            .ok()
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let body = bounded_read(&dir.join("index.json"), INDEX_LIMIT).ok()?;
            let sig = bounded_read(&dir.join("index.json.sig"), SIGNATURE_LIMIT).ok()?;
            let meta = bounded_read(&dir.join("meta.json"), SIGNATURE_LIMIT)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default();
            accepted(&body, &sig, &meta, sources).ok()
        }
        Err(_) => None,
    }
}

pub(super) fn client(
    url: &Url,
    local: bool,
    seconds: u64,
) -> Result<reqwest::Client, reqwest::Error> {
    let origin = url.origin();
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(seconds))
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            let next = attempt.url();
            let allowed = if local {
                loopback(next) && next.origin() == origin
            } else {
                next.scheme() == "https"
            };
            if allowed && attempt.previous().len() < 10 {
                attempt.follow()
            } else {
                attempt.error("catalog redirect rejected")
            }
        }));
    if loopback(url) {
        builder = builder.no_proxy();
    }
    builder.build()
}

async fn get(client: &reqwest::Client, url: Url, limit: usize) -> Result<Vec<u8>, String> {
    let mut response = client
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err("catalog exceeds size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn fetch(url: &Url, sources: &Sources) -> Result<(Snapshot, Value), String> {
    let client = client(url, loopback(url), 15).map_err(|e| e.to_string())?;
    let mut sig_url = url.clone();
    sig_url.set_path(&format!("{}.sig", url.path()));
    let (body, sig) = tokio::try_join!(
        get(&client, url.clone(), INDEX_LIMIT),
        get(&client, sig_url, SIGNATURE_LIMIT)
    )?;
    let saved = json!({"source":url.as_str(),"fetchedAt":timestamp()});
    let snapshot = accepted(&body, &sig, &saved, sources)?;
    let mut saved = saved;
    saved["body"] = json!(String::from_utf8(body).map_err(|e| e.to_string())?);
    saved["signature"] = json!(String::from_utf8(sig).map_err(|e| e.to_string())?);
    Ok((snapshot, saved))
}

fn save(dir: PathBuf, cache: &Value) -> Result<(), String> {
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    multicc_core::provider_store::atomic_write(&dir.join("snapshot.json"), cache)
}

pub(super) async fn refresh(app: &App) {
    let cache = &app.channels.catalog;
    let Ok(_guard) = cache.refresh.try_lock() else {
        // Wait for the in-flight refresh before responding with its snapshot.
        drop(cache.refresh.lock().await);
        return;
    };
    let sources = Sources::from_env();
    let dir = discovery::user_base(app).join("plugins-catalog");
    let old = {
        let dir = dir.clone();
        tokio::task::spawn_blocking(move || {
            load(&dir, &Sources::from_env()).and_then(|s| date(&s.index["updatedAt"]))
        })
        .await
        .unwrap_or_default()
    };
    let mut errors = Vec::new();
    for url in &sources.urls {
        match fetch(url, &sources).await {
            Ok((next, saved)) if date(&next.index["updatedAt"]) >= old => {
                let dir = dir.clone();
                match tokio::task::spawn_blocking(move || save(dir, &saved)).await {
                    Ok(Ok(())) => {
                        *cache.error.lock().unwrap() = Value::Null;
                        return;
                    }
                    Ok(Err(e)) => errors.push(e),
                    Err(e) => errors.push(e.to_string()),
                }
            }
            Ok(_) => errors.push("older than the cached list".to_owned()),
            Err(e) => errors.push(e),
        }
    }
    *cache.error.lock().unwrap() = json!({"message":errors.join("; "),"at":timestamp()});
}

pub(crate) async fn run(app: Arc<App>) {
    if std::env::var("MULTICC_PLUGIN_CATALOG_OFFLINE").as_deref() == Ok("1") {
        return;
    }
    let mut timer = tokio::time::interval_at(
        tokio::time::Instant::now() + Duration::from_secs(15),
        Duration::from_secs(86400),
    );
    loop {
        timer.tick().await;
        refresh(&app).await;
    }
}

pub(super) struct CatalogView {
    pub payload: Value,
    pub candidates: std::collections::HashMap<String, Candidate>,
}

pub(super) async fn payload(
    app: &Arc<App>,
    local: bool,
) -> Result<CatalogView, tokio::task::JoinError> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || {
        let sources = Sources::from_env();
        let snapshot = load(
            &discovery::user_base(&app).join("plugins-catalog"),
            &sources,
        );
        let error = app.channels.catalog.error.lock().unwrap().clone();
        view::payload(&app, local, snapshot.as_ref(), &sources, error)
    })
    .await
}
