//! Pricing routes use the existing models.dev cache and bundled seed.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant, SystemTime},
};

use multicc_core::{
    js::{serde::js_to_number, string::js_trim},
    provider_store,
};
use reqwest::{header, Url};
use serde_json::{json, Value};
use tokio::sync::{watch, Mutex as AsyncMutex};

use super::super::App;

const URL: &str = "https://models.dev/api.json";
const SEED: &str = include_str!("../../../../src/pricing/seed-prices.json");
const INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const DISK_TTL: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 16 * 1024 * 1024;
const PREFERRED: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "deepseek",
    "zhipuai",
    "zai",
    "moonshotai",
    "alibaba",
    "xai",
    "mistral",
    "minimax",
];

fn normalize(model: &str) -> String {
    let model = js_trim(model).to_lowercase();
    let mut model = model.as_str();
    if model.ends_with(']') {
        if let Some(start) = model.rfind('[') {
            model = js_trim(&model[..start]);
        }
    }
    if let Some((prefix, suffix)) = model.rsplit_once(':') {
        if !suffix.contains('/') {
            model = js_trim(prefix);
        }
    }
    if let Some((_, id)) = model.rsplit_once('/') {
        model = js_trim(id);
    }
    static DATED: OnceLock<regex::Regex> = OnceLock::new();
    let dated = DATED
        .get_or_init(|| regex::Regex::new(r"-(?:[0-9]{8}|[0-9]{4}-[0-9]{2}-[0-9]{2})$").unwrap());
    js_trim(&dated.replace(model, "")).to_string()
}

fn nonnegative(value: &Value) -> Option<f64> {
    if !(value.is_number() || value.as_str().is_some_and(|text| !js_trim(text).is_empty())) {
        return None;
    }
    let number = js_to_number(value);
    (number.is_finite() && number >= 0.).then_some(number)
}

struct Quote {
    provider: String,
    id: String,
    name: String,
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
    cache_write: Option<f64>,
    context: Option<f64>,
    blended: Option<f64>,
}

impl Quote {
    fn from_model(provider: &str, id: &str, row: &Value) -> Self {
        let price = |key| nonnegative(&row["cost"][key]);
        let input = price("input");
        let output = price("output");
        let blended = match (input, output) {
            (Some(i), Some(o)) => Some(i * 0.75 + o * 0.25),
            _ => input.or(output),
        };
        Self {
            provider: provider.into(),
            id: row["id"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(id)
                .into(),
            name: row["name"]
                .as_str()
                .filter(|v| !v.is_empty())
                .unwrap_or(id)
                .into(),
            input,
            output,
            cache_read: price("cache_read"),
            cache_write: price("cache_write"),
            context: nonnegative(&row["limit"]["context"]),
            blended,
        }
    }

    fn sort_price(&self) -> f64 {
        self.blended.unwrap_or(f64::INFINITY)
    }
}

#[derive(Default)]
struct Snapshot {
    source: Option<&'static str>,
    fetched_at: Option<String>,
    quotes: Vec<Quote>,
    exact: HashMap<String, Vec<usize>>,
    normalized: HashMap<String, Vec<usize>>,
    provider_count: usize,
    priced_count: usize,
}

impl Snapshot {
    fn build(catalog: &Value, source: &'static str, fetched_at: Option<String>) -> Self {
        let mut snapshot = Self {
            source: Some(source),
            fetched_at,
            ..Default::default()
        };
        let mut seen = HashSet::new();
        for (provider, entry) in catalog.as_object().into_iter().flatten() {
            if provider.is_empty() || provider.starts_with('_') {
                continue;
            }
            for (id, row) in entry["models"].as_object().into_iter().flatten() {
                if !row.is_object() {
                    continue;
                }
                let quote = Quote::from_model(provider, id, row);
                let index = snapshot.quotes.len();
                if quote.blended.is_some() {
                    snapshot.priced_count += 1;
                    snapshot
                        .exact
                        .entry(quote.id.to_lowercase())
                        .or_default()
                        .push(index);
                    let normalized = normalize(&quote.id);
                    if !normalized.is_empty() {
                        snapshot
                            .normalized
                            .entry(normalized)
                            .or_default()
                            .push(index);
                    }
                }
                seen.insert(provider);
                snapshot.quotes.push(quote);
            }
        }
        snapshot.provider_count = seen.len();
        snapshot
    }

    fn best(&self, indices: &[usize]) -> Option<&Quote> {
        let lookup = |index: &usize| &self.quotes[*index];
        for provider in PREFERRED {
            if let Some(quote) = indices
                .iter()
                .map(lookup)
                .find(|row| row.provider == *provider)
            {
                return Some(quote);
            }
        }
        let mut candidates: Vec<_> = indices.iter().map(lookup).collect();
        candidates.sort_by(|a, b| {
            a.sort_price()
                .total_cmp(&b.sort_price())
                .then_with(|| a.provider.cmp(&b.provider))
        });
        candidates.get(candidates.len() / 2).copied()
    }

    fn lookup(&self, query: &str) -> Value {
        let query = js_trim(query);
        let normalized = self.normalized.get(&normalize(query));
        let mut matched = "normalized";
        let hinted = query
            .split_once('/')
            .map(|(vendor, _)| vendor.to_lowercase())
            .filter(|vendor| PREFERRED.contains(&vendor.as_str()))
            .and_then(|vendor| {
                normalized?
                    .iter()
                    .map(|i| &self.quotes[*i])
                    .find(|q| q.provider == vendor)
            });
        let quote = hinted.or_else(|| {
            let exact = self
                .exact
                .get(&query.to_lowercase())
                .and_then(|rows| self.best(rows));
            if exact.is_some() {
                matched = "exact";
            }
            exact.or_else(|| normalized.and_then(|rows| self.best(rows)))
        });
        quote.map_or(Value::Null, |quote| {
            json!({
                "model":quote.id,"query":query,"providerKey":quote.provider,
                "input":quote.input,"output":quote.output,"cacheRead":quote.cache_read,
                "cacheWrite":quote.cache_write,"blended":quote.blended,"context":quote.context,
                "source":self.source,"matchedBy":matched,"fetchedAt":self.fetched_at
            })
        })
    }

    fn search(&self, query: &str, limit: usize) -> Value {
        let query = js_trim(query).to_lowercase();
        if query.is_empty() {
            return json!([]);
        }
        let mut matches: Vec<_> = self
            .quotes
            .iter()
            .filter(|row| {
                row.id.to_lowercase().contains(&query) || row.name.to_lowercase().contains(&query)
            })
            .collect();
        matches.sort_by(|a, b| {
            a.sort_price()
                .total_cmp(&b.sort_price())
                .then_with(|| a.id.cmp(&b.id))
                .then_with(|| a.provider.cmp(&b.provider))
        });
        Value::Array(
            matches
                .into_iter()
                .take(limit)
                .map(|quote| json!({
                    "model":quote.id,"name":quote.name,"providerKey":quote.provider,
                    "input":quote.input,"output":quote.output,"cacheRead":quote.cache_read,
                    "cacheWrite":quote.cache_write,"blended":quote.blended,"context":quote.context,
                    "priced":quote.blended.is_some(),"source":self.source,"fetchedAt":self.fetched_at
                }))
                .collect(),
        )
    }
}

#[derive(Default)]
struct State {
    snapshot: Arc<Snapshot>,
    disk_checked: Option<Instant>,
    error: Option<String>,
    inflight: Option<watch::Receiver<bool>>,
}

struct Pricing {
    cache: PathBuf,
    opencode: PathBuf,
    seed: PathBuf,
    remote: String,
    state: AsyncMutex<State>,
}

fn service(app: &App) -> Arc<Pricing> {
    static SHARED: OnceLock<Mutex<HashMap<PathBuf, Arc<Pricing>>>> = OnceLock::new();
    let mut stores = SHARED
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    stores
        .entry(app.data_root.clone())
        .or_insert_with(|| {
            let cache = std::env::var_os("MULTICC_PRICING_CACHE_DIR")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| app.home_dir.join(".multicc/pricing"));
            Arc::new(Pricing {
                cache,
                opencode: app.home_dir.join(".cache/opencode/models.json"),
                seed: app.package_root.join("src/pricing/seed-prices.json"),
                remote: std::env::var("MULTICC_PRICING_REMOTE_URL")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| URL.into()),
                state: AsyncMutex::new(State::default()),
            })
        })
        .clone()
}

fn iso(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(time).to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn millis(stamp: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(stamp?)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

impl Pricing {
    fn load(&self) -> (Snapshot, Option<String>) {
        let cache = self.cache.join("models-dev.json");
        let mut error = None;
        for (source, path) in [
            ("models.dev", &cache),
            ("opencode-cache", &self.opencode),
            ("seed", &self.seed),
        ] {
            let catalog = match provider_store::read(path) {
                Ok(Some(value)) => value,
                Ok(None) => continue,
                Err(err) => {
                    error.get_or_insert(format!("cannot read {source} pricing catalog: {err}"));
                    continue;
                }
            };
            let at = if source == "models.dev" {
                provider_store::read(&self.cache.join("meta.json"))
                    .ok()
                    .flatten()
                    .and_then(|meta| {
                        let at = meta["fetchedAt"].as_str()?;
                        millis(Some(at)).map(|_| at.to_string())
                    })
            } else {
                None
            };
            let at = at.or_else(|| std::fs::metadata(path).ok()?.modified().ok().map(iso));
            let catalog = Snapshot::build(&catalog, source, at);
            if catalog.priced_count != 0 {
                return (catalog, error);
            }
        }
        let seed: Value = serde_json::from_str(SEED).expect("bundled pricing seed JSON");
        let at = seed["_meta"]["generatedAt"].as_str().map(str::to_string);
        (Snapshot::build(&seed, "seed", at), error)
    }

    async fn inspect(self: &Arc<Self>) -> (Arc<Snapshot>, Value) {
        let mut state = self.state.lock().await;
        if state.inflight.is_none() && state.disk_checked.is_none_or(|at| at.elapsed() >= DISK_TTL)
        {
            let service = self.clone();
            match tokio::task::spawn_blocking(move || service.load()).await {
                Ok((snapshot, error)) => {
                    state.snapshot = Arc::new(snapshot);
                    if state.error.is_none() {
                        state.error = error;
                    }
                }
                Err(_) => state.error = Some("pricing catalog read failed".into()),
            }
            state.disk_checked = Some(Instant::now());
        }
        let snapshot = state.snapshot.clone();
        let age = millis(snapshot.fetched_at.as_deref()).map(|ts| super::super::now_ms() - ts);
        let status = json!({"source":snapshot.source,"fetchedAt":snapshot.fetched_at,
            "modelCount":snapshot.quotes.len(),"providerCount":snapshot.provider_count,"pricedCount":snapshot.priced_count,
            "stale":age.is_none_or(|age| age > (INTERVAL.as_millis() as i64) * 2),
            "lastError":state.error,"refreshing":state.inflight.is_some(),"remoteUrl":self.remote});
        (snapshot, status)
    }

    async fn download(self: &Arc<Self>, app: &App, force: bool) -> Result<Snapshot, String> {
        let url = Url::parse(&self.remote).map_err(|_| "invalid pricing URL")?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("invalid pricing URL".into());
        }
        let cache_path = self.cache.join("models-dev.json");
        let meta_path = self.cache.join("meta.json");
        let paths = (cache_path.clone(), meta_path.clone());
        let remote = self.remote.clone();
        let etag = tokio::task::spawn_blocking(move || {
            if force || !paths.0.is_file() {
                return None;
            }
            let meta = provider_store::read(&paths.1).ok().flatten()?;
            if meta["url"].as_str().is_some_and(|url| url != remote) {
                return None;
            }
            meta["etag"]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        })
        .await
        .map_err(|_| "pricing metadata read failed")?;
        let proxy = app
            .outbound
            .proxy_for_url(&url)
            .await
            .map_err(|_| "pricing egress unavailable")?;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none());
        if !proxy.is_empty() {
            builder =
                builder.proxy(reqwest::Proxy::all(proxy).map_err(|_| "invalid pricing proxy")?);
        }
        let client = tokio::task::spawn_blocking(move || builder.build())
            .await
            .map_err(|_| "pricing HTTP setup failed")?
            .map_err(|_| "pricing HTTP setup failed")?;
        let mut request = client.get(url).header(header::ACCEPT, "application/json");
        if let Some(tag) = &etag {
            request = request.header(header::IF_NONE_MATCH, tag.as_str());
        }
        let mut response = request.send().await.map_err(|error| {
            if error.is_timeout() {
                "pricing request timed out"
            } else {
                "pricing request failed"
            }
        })?;
        let unchanged = response.status() == reqwest::StatusCode::NOT_MODIFIED;
        if !unchanged && !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        let tag = response
            .headers()
            .get(header::ETAG)
            .and_then(|etag| etag.to_str().ok())
            .map(str::to_string)
            .or(etag);
        let mut bytes = Vec::new();
        if !unchanged {
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|_| "pricing response read failed")?
            {
                if bytes.len() + chunk.len() > MAX_BYTES {
                    return Err("pricing response exceeds size limit".into());
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        let remote = self.remote.clone();
        tokio::task::spawn_blocking(move || {
            let _lock = provider_store::lock(&cache_path)?;
            let catalog = if unchanged {
                provider_store::read(&cache_path)?.ok_or("missing catalog for pricing 304")?
            } else {
                serde_json::from_slice(&bytes).map_err(|_| "remote pricing payload is not JSON")?
            };
            let at = iso(SystemTime::now());
            let snapshot = Snapshot::build(&catalog, "models.dev", Some(at.clone()));
            if unchanged && snapshot.priced_count == 0 {
                return Err("cached pricing catalog has no priced models".into());
            }
            if !unchanged && snapshot.priced_count < 50 {
                return Err(format!(
                    "remote payload rejected: only {} priced model(s)",
                    snapshot.priced_count
                ));
            }
            if !unchanged {
                provider_store::atomic_write(&cache_path, &catalog)?;
            }
            provider_store::atomic_write(
                &meta_path,
                &json!({"etag":tag,"fetchedAt":at,"url":remote}),
            )?;
            Ok(snapshot)
        })
        .await
        .map_err(|_| "pricing cache write failed")?
    }

    async fn refresh(self: &Arc<Self>, app: &Arc<App>, force: bool) -> Value {
        self.inspect().await;
        let mut receiver = {
            let mut state = self.state.lock().await;
            if let Some(receiver) = &state.inflight {
                receiver.clone()
            } else {
                let (tx, rx) = watch::channel(false);
                state.inflight = Some(rx.clone());
                let service = self.clone();
                let app = app.clone();
                tokio::spawn(async move {
                    let download = service.download(&app, force).await;
                    let mut state = service.state.lock().await;
                    state.inflight = None;
                    match download {
                        Ok(snapshot) => {
                            state.snapshot = Arc::new(snapshot);
                            state.error = None;
                            state.disk_checked = Some(Instant::now());
                        }
                        Err(error) => state.error = Some(error),
                    }
                    tx.send_replace(true);
                });
                rx
            }
        };
        while !*receiver.borrow_and_update() {
            if receiver.changed().await.is_err() {
                let mut state = self.state.lock().await;
                if state
                    .inflight
                    .as_ref()
                    .is_some_and(|active| active.same_channel(&receiver))
                {
                    state.inflight = None;
                    state.error = Some("pricing refresh interrupted".into());
                }
                break;
            }
        }
        self.inspect().await.1
    }
}

pub(super) async fn status(app: &App) -> Value {
    service(app).inspect().await.1
}

pub(super) async fn lookup(app: &App, models: Vec<String>) -> Result<(Value, Value), &'static str> {
    let (snapshot, status) = service(app).inspect().await;
    let prices = tokio::task::spawn_blocking(move || {
        Value::Object(
            models
                .into_iter()
                .map(|model| {
                    let price = snapshot.lookup(&model);
                    (model, price)
                })
                .collect(),
        )
    })
    .await
    .map_err(|_| "pricing lookup failed")?;
    Ok((prices, status))
}

pub(super) async fn search(
    app: &App,
    query: String,
    limit: usize,
) -> Result<(Value, Value), &'static str> {
    let (snapshot, status) = service(app).inspect().await;
    let rows = tokio::task::spawn_blocking(move || snapshot.search(&query, limit))
        .await
        .map_err(|_| "pricing search failed")?;
    Ok((rows, status))
}

pub(super) async fn refresh(app: &Arc<App>, force: bool) -> Value {
    service(app).refresh(app, force).await
}

pub(super) fn start(app: &Arc<App>) -> tokio::task::JoinHandle<()> {
    let app = Arc::downgrade(app);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(30)).await;
        while let Some(app) = app.upgrade() {
            let service = service(&app);
            let (snapshot, _) = service.inspect().await;
            let stale = snapshot.source != Some("models.dev")
                || millis(snapshot.fetched_at.as_deref())
                    .is_none_or(|ms| super::super::now_ms() - ms >= INTERVAL.as_millis() as i64);
            if stale {
                service.refresh(&app, false).await;
            }
            drop(app);
            tokio::time::sleep(INTERVAL).await;
        }
    })
}
