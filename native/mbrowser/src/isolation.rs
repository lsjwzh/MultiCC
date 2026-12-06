use crate::chrome as CH;
use crate::error::{MbError, MbResult};
use crate::paths as P;
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

const SECOND_LEVEL: &[&str] = &[
    "co.uk", "org.uk", "ac.uk", "com.cn", "net.cn", "org.cn", "gov.cn", "com.hk", "com.tw",
    "co.jp", "ne.jp", "or.jp", "co.kr", "com.au", "net.au", "co.nz", "com.sg", "com.my", "com.in",
    "com.br", "com.mx", "com.tr", "co.za", "co.id", "com.vn", "com.ph",
];

fn id_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$").unwrap())
}

pub fn is_iso_ref(name: &str) -> bool {
    name.starts_with("iso:")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IsoRef {
    pub plugin_id: Option<String>,
    pub profile_id: String,
}

pub fn parse_iso_ref(raw: &str) -> MbResult<IsoRef> {
    if !raw.starts_with("iso:") {
        return Err(MbError::usage(format!("not an isolation ref: {raw}")));
    }
    let rest = &raw[4..];
    if rest.is_empty() {
        return Err(MbError::usage("isolation ref needs an id: iso:<id>"));
    }
    if let Some((plug, prof)) = rest.split_once('/') {
        if plug.is_empty()
            || prof.is_empty()
            || prof.contains('/')
            || !id_re().is_match(plug)
            || !id_re().is_match(prof)
        {
            return Err(MbError::usage(format!("invalid isolation ref: {raw}")));
        }
        return Ok(IsoRef {
            plugin_id: Some(plug.to_string()),
            profile_id: prof.to_string(),
        });
    }
    if !id_re().is_match(rest) {
        return Err(MbError::usage(format!("invalid isolation ref: {raw}")));
    }
    Ok(IsoRef {
        plugin_id: None,
        profile_id: rest.to_string(),
    })
}

pub fn daemon_name(plugin_id: &str, profile_id: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(format!("{plugin_id}/{profile_id}").as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("iso-{hex}")
}

pub fn site_of(host: &str) -> String {
    let clean = host.trim().trim_matches('.').to_lowercase();
    if clean.is_empty() {
        return String::new();
    }
    if clean.contains(':') || clean.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return clean;
    }
    let labels: Vec<&str> = clean.split('.').collect();
    if labels.len() <= 2 {
        return clean;
    }
    let last_two = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
    if SECOND_LEVEL.contains(&last_two.as_str()) && labels.len() >= 3 {
        labels[labels.len() - 3..].join(".")
    } else {
        last_two
    }
}

pub fn host_of(target: &str) -> MbResult<String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err(MbError::usage("domain or URL is required"));
    }
    let lowered = trimmed.to_lowercase();
    for bad in [
        "about:",
        "file:",
        "data:",
        "javascript:",
        "chrome:",
        "chrome-extension:",
    ] {
        if lowered.starts_with(bad) {
            return Err(MbError::usage(format!(
                "unsupported scheme in target: {target}"
            )));
        }
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate)
        .map_err(|_| MbError::usage(format!("invalid domain or URL: {target}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(MbError::usage(format!(
            "unsupported scheme in target: {target}"
        )));
    }
    let host = parsed
        .host_str()
        .map(|h| h.trim_end_matches('.').to_lowercase())
        .unwrap_or_default();
    if host.is_empty() {
        return Err(MbError::usage(format!("invalid domain or URL: {target}")));
    }
    Ok(host)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteStat {
    pub site: String,
    pub visits: i64,
    pub cookies: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileSitesResult {
    pub sites: Option<Vec<SiteStat>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub problems: Vec<String>,
}

fn open_immutable_ro(file: &Path) -> Result<Connection, rusqlite::Error> {
    let url = Url::from_file_path(file)
        .map(|u| format!("{u}?immutable=1"))
        .unwrap_or_else(|_| format!("file:{}?immutable=1", file.display()));
    Connection::open_with_flags(
        url,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
}

fn extract_host_from_rest(rest: &str) -> String {
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let no_user = authority.rsplit('@').next().unwrap_or(authority);
    if no_user.starts_with('[') {
        no_user
            .split(']')
            .next()
            .unwrap_or(no_user)
            .trim_start_matches('[')
            .to_string()
    } else {
        no_user.split(':').next().unwrap_or(no_user).to_string()
    }
}

pub fn profile_sites(user_data_dir: &Path) -> ProfileSitesResult {
    let mut map: HashMap<String, SiteStat> = HashMap::new();
    let mut problems: Vec<String> = Vec::new();

    let history_path = user_data_dir.join("Default").join("History");
    if history_path.is_file() {
        match open_immutable_ro(&history_path) {
            Ok(conn) => {
                let sql = "SELECT substr(url, instr(url, '://') + 3) AS rest, SUM(visit_count) AS n FROM urls WHERE url LIKE 'http%' GROUP BY rest";
                match conn.prepare(sql) {
                    Ok(mut stmt) => {
                        let rows = stmt.query_map([], |row| {
                            let rest: String = row.get(0)?;
                            let n: i64 = row.get(1)?;
                            Ok((rest, n))
                        });
                        if let Ok(iter) = rows {
                            for item in iter.flatten() {
                                let host = extract_host_from_rest(&item.0);
                                let site = site_of(&host);
                                if site.is_empty() {
                                    continue;
                                }
                                let entry = map.entry(site.clone()).or_insert(SiteStat {
                                    site,
                                    visits: 0,
                                    cookies: 0,
                                });
                                entry.visits += item.1;
                            }
                        }
                    }
                    Err(e) => problems.push(format!("History: {e}")),
                }
            }
            Err(e) => problems.push(format!("History: {e}")),
        }
    }

    let cookies_path = user_data_dir.join("Default").join("Cookies");
    if cookies_path.is_file() {
        match open_immutable_ro(&cookies_path) {
            Ok(conn) => {
                let sql = "SELECT host_key AS host, COUNT(*) AS n FROM cookies GROUP BY host_key";
                match conn.prepare(sql) {
                    Ok(mut stmt) => {
                        let rows = stmt.query_map([], |row| {
                            let host: String = row.get(0)?;
                            let n: i64 = row.get(1)?;
                            Ok((host, n))
                        });
                        if let Ok(iter) = rows {
                            for item in iter.flatten() {
                                let site = site_of(&item.0);
                                if site.is_empty() {
                                    continue;
                                }
                                let entry = map.entry(site.clone()).or_insert(SiteStat {
                                    site,
                                    visits: 0,
                                    cookies: 0,
                                });
                                entry.cookies += item.1;
                            }
                        }
                    }
                    Err(e) => problems.push(format!("Cookies: {e}")),
                }
            }
            Err(e) => problems.push(format!("Cookies: {e}")),
        }
    }

    let mut sites: Vec<SiteStat> = map.into_values().collect();
    sites.sort_by(|a, b| {
        b.visits
            .cmp(&a.visits)
            .then_with(|| b.cookies.cmp(&a.cookies))
            .then_with(|| a.site.cmp(&b.site))
    });

    ProfileSitesResult {
        sites: Some(sites),
        reason: None,
        problems,
    }
}

pub fn is_isolation_plugin(plugin: &Value) -> bool {
    let Some(cmds) = plugin.get("commands").and_then(Value::as_array) else {
        return false;
    };
    let set: HashSet<&str> = cmds.iter().filter_map(Value::as_str).collect();
    set.contains("list") && set.contains("launch") && set.contains("browser-read")
}

pub fn plugin_data_root(plugin_id: &str) -> PathBuf {
    if let Ok(root) = std::env::var("MBROWSER_ISO_DATA_ROOT") {
        if !root.is_empty() {
            return PathBuf::from(root).join(plugin_id);
        }
    }
    let data = std::env::var("MULTICC_DATA_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| P::home_dir().join(".multicc"));
    data.join("plugins-data").join(plugin_id)
}

pub fn base_url() -> String {
    std::env::var("MULTICC_BASE_URL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:3000".to_string())
        .trim_end_matches('/')
        .to_string()
}

pub async fn fetch_plugins() -> MbResult<Vec<Value>> {
    let url = format!("{}/api/plugins", base_url());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(40_000))
        .build()
        .map_err(|e| MbError::new("multicc_unavailable", format!("http client: {e}")))?;
    let resp = client.get(&url).send().await.map_err(|e| {
        MbError::new(
            "multicc_unavailable",
            format!("cannot reach MultiCC at {}: {e}", base_url()),
        )
    })?;
    if !resp.status().is_success() {
        return Err(MbError::new(
            "plugin_error",
            format!("GET {url} returned HTTP {}", resp.status().as_u16()),
        ));
    }
    let data: Value = resp
        .json()
        .await
        .map_err(|e| MbError::new("plugin_error", format!("invalid JSON from {url}: {e}")))?;
    let list = if let Some(arr) = data.as_array() {
        arr.clone()
    } else if let Some(arr) = data.get("plugins").and_then(Value::as_array) {
        arr.clone()
    } else {
        Vec::new()
    };
    Ok(list.into_iter().filter(is_isolation_plugin).collect())
}

pub async fn run_plugin(plugin_id: &str, command: &str, input: Option<Value>) -> MbResult<Value> {
    let encoded: String = url::form_urlencoded::byte_serialize(plugin_id.as_bytes()).collect();
    let url = format!("{}/api/plugins/{encoded}/run", base_url());
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(40_000))
        .build()
        .map_err(|e| MbError::new("multicc_unavailable", format!("http client: {e}")))?;
    let body = match input {
        Some(v) => json!({ "command": command, "input": v }),
        None => json!({ "command": command }),
    };
    let resp = client.post(&url).json(&body).send().await.map_err(|e| {
        MbError::new(
            "multicc_unavailable",
            format!("cannot reach MultiCC at {}: {e}", base_url()),
        )
    })?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
    if !status.is_success() {
        let msg = data
            .get("error")
            .or_else(|| data.get("message"))
            .and_then(Value::as_str)
            .unwrap_or(&text);
        return Err(MbError::new(
            "plugin_error",
            format!(
                "plugin {plugin_id} {command} failed (HTTP {}): {msg}",
                status.as_u16()
            ),
        ));
    }
    if let Some(err) = data.get("error").and_then(Value::as_str) {
        return Err(MbError::new(
            "plugin_error",
            format!("plugin {plugin_id} {command}: {err}"),
        ));
    }
    Ok(data.get("output").cloned().unwrap_or(data))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlInfo {
    pub control: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(rename = "wsUrl", skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
}

pub async fn control_of(profile: &Value, user_data_dir: &Path) -> ControlInfo {
    let running = profile
        .get("running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !running {
        return ControlInfo {
            control: "stopped".to_string(),
            port: None,
            ws_url: None,
        };
    }
    if let Some(bc) = profile.get("browserControl") {
        let proto = bc.get("protocol").and_then(Value::as_str).unwrap_or("");
        let ws = bc.get("wsUrl").and_then(Value::as_str).unwrap_or("");
        if proto == "multicc-browser-control-v1" && ws.starts_with("pipe:///") {
            return ControlInfo {
                control: "agent".to_string(),
                port: None,
                ws_url: Some(ws.to_string()),
            };
        }
    }
    if let Some(ap) = CH::read_dev_tools_active_port(user_data_dir) {
        if CH::port_open(ap.port, "127.0.0.1", 800).await {
            let holder = CH::singleton_lock_holder(user_data_dir);
            let prof_pid = profile.get("pid").and_then(Value::as_u64).map(|p| p as u32);
            let pid_ok = match (holder, prof_pid) {
                (Some(h), Some(p)) => h == p,
                _ => true,
            };
            if pid_ok {
                return ControlInfo {
                    control: "cdp".to_string(),
                    port: Some(ap.port),
                    ws_url: Some(format!("ws://127.0.0.1:{}{}", ap.port, ap.ws_path)),
                };
            }
        }
    }
    ControlInfo {
        control: "read".to_string(),
        port: None,
        ws_url: None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsoEnvironment {
    #[serde(rename = "ref")]
    pub env_ref: String,
    #[serde(rename = "pluginId")]
    pub plugin_id: String,
    #[serde(rename = "pluginName")]
    pub plugin_name: String,
    pub id: String,
    pub account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<String>,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    pub control: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(rename = "wsUrl", skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
    #[serde(rename = "userDataDir")]
    pub user_data_dir: String,
    pub sites: Vec<SiteStat>,
    #[serde(rename = "sitesReason", skip_serializing_if = "Option::is_none")]
    pub sites_reason: Option<String>,
    #[serde(rename = "sourceRevision", skip_serializing_if = "Option::is_none")]
    pub source_revision: Option<Value>,
}

impl IsoEnvironment {
    pub fn public_json(&self) -> Value {
        let mut val = serde_json::to_value(self).unwrap_or_else(|_| json!({}));
        if let Some(obj) = val.as_object_mut() {
            obj.remove("sourceRevision");
        }
        val
    }
}

fn build_source_revision(profile: &Value, list_output: &Value) -> Value {
    let sub_id = profile
        .get("subscription")
        .and_then(|s| s.get("id"))
        .and_then(Value::as_str)
        .or_else(|| profile.get("subscriptionId").and_then(Value::as_str));
    let subscription = sub_id.and_then(|sid| {
        list_output
            .get("subscriptions")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|s| s.get("id").and_then(Value::as_str) == Some(sid))
            })
            .map(|s| {
                json!({
                    "id": sid,
                    "updatedAt": s.get("updatedAt").cloned().unwrap_or(Value::Null),
                    "sourceBytes": s.get("sourceBytes").cloned().unwrap_or(Value::Null),
                })
            })
    });
    json!({
        "profileCreatedAt": profile.get("createdAt").cloned().unwrap_or(Value::Null),
        "profileUpdatedAt": profile.get("updatedAt").cloned().unwrap_or(Value::Null),
        "subscription": subscription,
        "confidence": "public_metadata",
    })
}

pub async fn list_environments() -> MbResult<Vec<IsoEnvironment>> {
    let plugins = fetch_plugins().await?;
    let mut raw_entries: Vec<IsoEnvironment> = Vec::new();
    let mut id_counts: HashMap<String, usize> = HashMap::new();

    for plugin in plugins {
        let plugin_id = plugin
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if plugin_id.is_empty() {
            continue;
        }
        let plugin_name = plugin
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(&plugin_id)
            .to_string();

        let Ok(list_out) = run_plugin(&plugin_id, "list", None).await else {
            continue;
        };
        let profiles = list_out
            .get("profiles")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let data_root = plugin_data_root(&plugin_id);

        for prof in profiles {
            let id = prof
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if id.is_empty() {
                continue;
            }
            *id_counts.entry(id.clone()).or_insert(0) += 1;
            let name = prof
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&id)
                .to_string();
            let notes = prof
                .get("note")
                .or_else(|| prof.get("notes"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let node = prof
                .get("egressText")
                .or_else(|| prof.get("nodeName"))
                .or_else(|| prof.get("node"))
                .or_else(|| prof.get("proxyName"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let running = prof
                .get("running")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pid = prof.get("pid").and_then(Value::as_u64).map(|p| p as u32);

            let user_data_dir = prof
                .get("userDataDir")
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| data_root.join("chrome-profiles").join(&id));

            let ctrl = control_of(&prof, &user_data_dir).await;
            let ps = profile_sites(&user_data_dir);
            let rev = build_source_revision(&prof, &list_out);

            raw_entries.push(IsoEnvironment {
                env_ref: format!("iso:{id}"),
                plugin_id: plugin_id.clone(),
                plugin_name: plugin_name.clone(),
                id,
                account: name,
                note: notes,
                egress: node,
                running,
                pid,
                control: ctrl.control,
                port: ctrl.port,
                ws_url: ctrl.ws_url,
                user_data_dir: user_data_dir.to_string_lossy().into_owned(),
                sites: ps.sites.unwrap_or_default(),
                sites_reason: ps.reason,
                source_revision: Some(rev),
            });
        }
    }

    for entry in &mut raw_entries {
        if id_counts.get(&entry.id).copied().unwrap_or(0) > 1 {
            entry.env_ref = format!("iso:{}/{}", entry.plugin_id, entry.id);
        }
    }
    Ok(raw_entries)
}

pub async fn resolve_environment(raw_ref: &str) -> MbResult<IsoEnvironment> {
    let parsed = parse_iso_ref(raw_ref)?;
    let list = list_environments().await?;
    let matches: Vec<IsoEnvironment> = list
        .into_iter()
        .filter(|e| {
            e.id == parsed.profile_id
                && parsed
                    .plugin_id
                    .as_deref()
                    .map(|p| p == e.plugin_id)
                    .unwrap_or(true)
        })
        .collect();
    match matches.len() {
        0 => Err(MbError::new(
            "no_environment",
            format!("isolation environment {raw_ref} not found"),
        )),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(MbError::usage(format!(
            "isolation id {} exists in multiple plugins; qualify as iso:<pluginId>/{}",
            parsed.profile_id, parsed.profile_id
        ))),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteCandidate {
    #[serde(rename = "ref")]
    pub env_ref: String,
    pub account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub egress: Option<String>,
    pub running: bool,
    pub control: String,
    pub visits: i64,
    pub cookies: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub host: String,
    pub site: String,
    pub choice: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control: Option<String>,
    pub candidates: Vec<RouteCandidate>,
    pub reason: String,
}

pub fn route_target(
    target: &str,
    environments: &[IsoEnvironment],
    fallback: &str,
) -> MbResult<RouteDecision> {
    let host = host_of(target)?;
    let site = site_of(&host);

    let mut candidates: Vec<RouteCandidate> = Vec::new();
    for env in environments {
        let Some(hit) = env.sites.iter().find(|s| s.site == site) else {
            continue;
        };
        let has_any_visits = env.sites.iter().any(|s| s.visits > 0);
        let matched = hit.visits > 0 || (!has_any_visits && hit.cookies > 0);
        if !matched {
            continue;
        }
        candidates.push(RouteCandidate {
            env_ref: env.env_ref.clone(),
            account: env.account.clone(),
            note: env.note.clone(),
            egress: env.egress.clone(),
            running: env.running,
            control: env.control.clone(),
            visits: hit.visits,
            cookies: hit.cookies,
        });
    }

    candidates.sort_by(|a, b| {
        b.visits
            .cmp(&a.visits)
            .then_with(|| b.cookies.cmp(&a.cookies))
            .then_with(|| a.env_ref.cmp(&b.env_ref))
    });

    if candidates.len() == 1 {
        let c = &candidates[0];
        Ok(RouteDecision {
            host,
            site: site.clone(),
            choice: Some(c.env_ref.clone()),
            kind: "isolation".to_string(),
            control: Some(c.control.clone()),
            reason: format!("only {} ({}) has used {}", c.env_ref, c.account, site),
            candidates,
        })
    } else if candidates.len() > 1 {
        Ok(RouteDecision {
            host,
            site: site.clone(),
            choice: None,
            kind: "ambiguous".to_string(),
            control: None,
            reason: format!(
                "{} isolation environments have used {}; ask the user which account to use",
                candidates.len(),
                site
            ),
            candidates,
        })
    } else {
        Ok(RouteDecision {
            host,
            site: site.clone(),
            choice: Some(fallback.to_string()),
            kind: "fallback".to_string(),
            control: None,
            reason: format!(
                "no isolation environment has used {}; falling back to {}",
                site, fallback
            ),
            candidates,
        })
    }
}

const ROUTE_TTL_MS: u64 = 24 * 60 * 60 * 1000;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn session_owner() -> String {
    std::env::var("MULTICC_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "cli".to_string())
}

pub fn read_sticky_route(owner: &str) -> Option<String> {
    let data = P::read_json(&P::routes_path())?;
    let entry = data.get(owner)?;
    let ts = entry.get("at").and_then(Value::as_u64).unwrap_or(0);
    if now_ms().saturating_sub(ts) > ROUTE_TTL_MS {
        return None;
    }
    entry
        .get("profile")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn write_sticky_route(owner: &str, profile: Option<&str>) {
    let path = P::routes_path();
    let mut map = P::read_json(&path)
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let now = now_ms();
    map.retain(|_, v| {
        let ts = v.get("at").and_then(Value::as_u64).unwrap_or(0);
        now.saturating_sub(ts) <= ROUTE_TTL_MS
    });
    match profile {
        Some(p) => {
            map.insert(owner.to_string(), json!({ "profile": p, "at": now }));
        }
        None => {
            map.remove(owner);
        }
    }
    let _ = P::write_json(&path, &Value::Object(map));
}
