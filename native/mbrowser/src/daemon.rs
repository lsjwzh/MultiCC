#[cfg(unix)]
use crate::actions;
use crate::cdp::{self, CdpClient};
use crate::chrome as CH;
use crate::error::{MbError, MbResult};
use crate::gateway;
use crate::main_chrome;
use crate::page_session::PageSession;
use crate::paths as P;
#[cfg(unix)]
use crate::seed;
use crate::version::VERSION;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use serde_json::Map;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
#[cfg(unix)]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const HEALTH_INTERVAL_MS: u64 = 15_000;
const BACKOFF_MS: &[u64] = &[1000, 2000, 5000, 10_000];
const MAX_FAILURES: usize = 5;
const FAILURE_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Nothing in gateway/core ever stopped an mbrowser daemon: profiles were
/// deactivated, sessions ended and `serve` restarted while every daemon stayed
/// resident, so abandoned ones piled up for days. A daemon now retires itself
/// after this long without a single IPC request; `ensure_daemon` transparently
/// starts a new one on the next call, and `launch_managed` reattaches to a
/// Chrome that is still running, so nothing a client holds is lost.
const IDLE_TIMEOUT_MS: u64 = 45 * 60 * 1000;
/// How often the idle watcher samples the clock.
const IDLE_CHECK_MS: u64 = 60_000;

/// True once the daemon has gone `budget_ms` without a request. A zero budget
/// keeps the old forever-resident behaviour for anyone who needs it.
fn idle_expired(last_activity_ms: u64, now_ms: u64, budget_ms: u64) -> bool {
    budget_ms > 0 && now_ms.saturating_sub(last_activity_ms) >= budget_ms
}

/// Configured idle budget; `MBROWSER_DAEMON_IDLE_MS=0` disables retirement.
fn idle_timeout_ms() -> u64 {
    std::env::var("MBROWSER_DAEMON_IDLE_MS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(IDLE_TIMEOUT_MS)
}

/// Whether an idle retirement must leave Chrome running. Only a headless
/// Chrome this daemon launched itself is reclaimed: it has no window a user
/// could still be looking at and exists purely to serve automation. The
/// everyday Chrome, an externally attached one, one we merely reused and any
/// headed window are always left alone.
fn idle_keeps_chrome(kind: &str, attach_only: bool, owned: bool, headed: bool) -> bool {
    kind == "main" || attach_only || !owned || headed
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetInfo {
    pub id: String,
    #[serde(rename = "type")]
    pub target_type: String,
    pub title: String,
    pub url: String,
    #[serde(rename = "openerId")]
    pub opener_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OwnerState {
    pub tabs: Vec<String>,
    pub current: Option<String>,
}

struct DaemonInner {
    kind: String,
    phase: String,
    reason: Option<String>,
    headed: bool,
    owned: bool,
    attach_only: bool,
    cdp_url: Option<String>,
    gateway_attach: bool,
    browser_path: Option<String>,
    user_data_dir: Option<PathBuf>,
    chrome_pid: Option<u32>,
    port: Option<u16>,
    restarts: u64,
    failures: Vec<u64>,
    cdp: Option<CdpClient>,
    targets: HashMap<String, TargetInfo>,
    pages: HashMap<String, Arc<PageSession>>,
    owners: HashMap<String, OwnerState>,
    notices: HashMap<String, Vec<String>>,
    config: Option<Value>,
}

pub struct Daemon {
    pub profile: String,
    pub started_at: Instant,
    pub socket_path: PathBuf,
    pub log_path: PathBuf,
    pub lock_path: PathBuf,
    pub state_path: PathBuf,
    inner: Mutex<DaemonInner>,
    shutting_down: AtomicBool,
    lifecycle_lock: tokio::sync::Mutex<()>,
    shutdown_tx: tokio::sync::Notify,
    keep_chrome_on_exit: AtomicBool,
    /// Wall-clock of the last IPC request; boot counts as activity.
    last_activity_ms: AtomicU64,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn short_id(id: &str) -> &str {
    &id[..id.len().min(8)]
}

impl Daemon {
    pub fn new(profile: String) -> MbResult<Arc<Self>> {
        let socket_path = P::socket_path(&profile)?;
        let log_path = P::log_path(&profile)?;
        let lock_path = P::lock_path(&profile)?;
        let state_path = P::state_path(&profile)?;
        let kind = if profile == main_chrome::MAIN_NAME {
            "main".to_string()
        } else {
            "managed".to_string()
        };
        Ok(Arc::new(Self {
            profile,
            started_at: Instant::now(),
            socket_path,
            log_path,
            lock_path,
            state_path,
            inner: Mutex::new(DaemonInner {
                kind,
                phase: "starting".to_string(),
                reason: None,
                headed: false,
                owned: false,
                attach_only: false,
                cdp_url: None,
                gateway_attach: false,
                browser_path: None,
                user_data_dir: None,
                chrome_pid: None,
                port: None,
                restarts: 0,
                failures: Vec::new(),
                cdp: None,
                targets: HashMap::new(),
                pages: HashMap::new(),
                owners: HashMap::new(),
                notices: HashMap::new(),
                config: None,
            }),
            shutting_down: AtomicBool::new(false),
            lifecycle_lock: tokio::sync::Mutex::new(()),
            shutdown_tx: tokio::sync::Notify::new(),
            keep_chrome_on_exit: AtomicBool::new(false),
            last_activity_ms: AtomicU64::new(now_ms()),
        }))
    }

    pub fn log(&self, line: &str) {
        let ts = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        if let Some(parent) = self.log_path.parent() {
            let _ = P::ensure_dir(parent, 0o700);
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = writeln!(f, "[{ts}] {line}");
        }
    }

    fn acquire_lock(&self) -> MbResult<()> {
        P::ensure_state_dirs()?;
        for _ in 0..3 {
            #[cfg(unix)]
            let opened = {
                use std::os::unix::fs::OpenOptionsExt;
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&self.lock_path)
            };
            #[cfg(not(unix))]
            let opened = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.lock_path);

            match opened {
                Ok(mut f) => {
                    let body = json!({
                        "pid": std::process::id(),
                        "startedAt": now_ms(),
                        "version": VERSION,
                    });
                    let _ = writeln!(f, "{body}");
                    return Ok(());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Some(existing) = P::read_json(&self.lock_path) {
                        if let Some(pid) = existing.get("pid").and_then(Value::as_u64) {
                            if P::process_alive(pid as u32) {
                                return Err(MbError::new(
                                    "daemon_running",
                                    format!(
                                        "daemon for {} is already running (pid {pid})",
                                        self.profile
                                    ),
                                ));
                            }
                        }
                    }
                    let _ = fs::remove_file(&self.lock_path);
                }
                Err(e) => {
                    return Err(MbError::new(
                        "lock_failed",
                        format!("failed to create lock {}: {e}", self.lock_path.display()),
                    ));
                }
            }
        }
        Err(MbError::new(
            "lock_failed",
            format!("could not acquire lock {}", self.lock_path.display()),
        ))
    }

    fn release_lock(&self) {
        let _ = fs::remove_file(&self.lock_path);
    }

    pub fn describe(&self) -> Value {
        let g = self.inner.lock().unwrap();
        let owners: Vec<String> = g.owners.keys().cloned().collect();
        let page_count = g
            .targets
            .values()
            .filter(|t| t.target_type == "page")
            .count();
        json!({
            "pong": true,
            "pid": std::process::id(),
            "version": VERSION,
            "profile": self.profile,
            "kind": g.kind,
            "chromePid": g.chrome_pid,
            "port": g.port,
            "headed": g.headed,
            "owned": g.owned,
            "attachOnly": g.attach_only,
            "cdpUrl": g.cdp_url.as_deref().map(gateway::redact),
            "userDataDir": g.user_data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "browser": g.browser_path,
            "uptime": self.started_at.elapsed().as_secs(),
            "restarts": g.restarts,
            "state": g.phase,
            "reason": g.reason,
            "socket": self.socket_path.to_string_lossy(),
            "owners": owners,
            "tabs": page_count,
            "idleMs": now_ms().saturating_sub(self.last_activity_ms.load(Ordering::SeqCst)),
            "idleTimeoutMs": idle_timeout_ms(),
        })
    }

    fn persist(&self) {
        let state = {
            let g = self.inner.lock().unwrap();
            json!({
                "profile": self.profile,
                "kind": g.kind,
                "pid": std::process::id(),
                "version": VERSION,
                "chromePid": g.chrome_pid,
                "port": g.port,
                "headed": g.headed,
                "owned": g.owned,
                "attachOnly": g.attach_only,
                "cdpUrl": g.cdp_url.as_deref().map(gateway::redact),
                "userDataDir": g.user_data_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "browser": g.browser_path,
                "owners": g.owners,
                "updatedAt": now_ms(),
            })
        };
        let _ = P::write_json(&self.state_path, &state);
    }

    fn restore_owners_from_disk(&self) {
        let Some(saved) = P::read_json(&self.state_path) else {
            return;
        };
        let Some(saved_owners) = saved.get("owners").and_then(Value::as_object) else {
            return;
        };
        let mut g = self.inner.lock().unwrap();
        let valid_ids: std::collections::HashSet<String> = g
            .targets
            .iter()
            .filter(|(_, t)| t.target_type == "page")
            .map(|(id, _)| id.clone())
            .collect();
        for (owner, val) in saved_owners {
            if let Ok(mut os) = serde_json::from_value::<OwnerState>(val.clone()) {
                os.tabs.retain(|id| valid_ids.contains(id));
                if let Some(ref cur) = os.current {
                    if !valid_ids.contains(cur) {
                        os.current = os.tabs.last().cloned();
                    }
                }
                if !os.tabs.is_empty() {
                    g.owners.insert(owner.clone(), os);
                }
            }
        }
    }

    pub fn target_title_url(&self, target_id: &str) -> (String, String) {
        let g = self.inner.lock().unwrap();
        g.targets
            .get(target_id)
            .map(|t| (t.title.clone(), t.url.clone()))
            .unwrap_or_default()
    }

    pub fn update_target_title_url(&self, target_id: &str, title: &str, url: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some(t) = g.targets.get_mut(target_id) {
            if !title.is_empty() {
                t.title = title.to_string();
            }
            if !url.is_empty() {
                t.url = url.to_string();
            }
        }
    }

    fn notify(&self, owner: &str, message: String) {
        let mut g = self.inner.lock().unwrap();
        g.notices
            .entry(owner.to_string())
            .or_default()
            .push(message);
    }

    #[cfg(unix)]
    fn take_notices(&self, owner: &str) -> Vec<String> {
        let mut g = self.inner.lock().unwrap();
        g.notices.remove(owner).unwrap_or_default()
    }

    fn claim_tab(&self, owner: &str, target_id: &str) {
        let mut g = self.inner.lock().unwrap();
        let os = g.owners.entry(owner.to_string()).or_default();
        if !os.tabs.iter().any(|t| t == target_id) {
            os.tabs.push(target_id.to_string());
        }
        os.current = Some(target_id.to_string());
    }

    fn owner_of(&self, target_id: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        for (owner, os) in &g.owners {
            if os.tabs.iter().any(|t| t == target_id) {
                return Some(owner.clone());
            }
        }
        None
    }

    pub(crate) fn current_tab(&self, owner: &str) -> Option<String> {
        let g = self.inner.lock().unwrap();
        let cur = g.owners.get(owner)?.current.as_ref()?;
        if g.targets
            .get(cur)
            .map(|t| t.target_type == "page")
            .unwrap_or(false)
        {
            Some(cur.clone())
        } else {
            None
        }
    }

    fn find_target(&self, selector: &str) -> Option<TargetInfo> {
        let g = self.inner.lock().unwrap();
        let pages: Vec<&TargetInfo> = g
            .targets
            .values()
            .filter(|t| t.target_type == "page")
            .collect();
        if let Some(t) = pages.iter().find(|t| t.id == selector) {
            return Some((*t).clone());
        }
        if let Some(t) = pages.iter().find(|t| t.id.starts_with(selector)) {
            return Some((*t).clone());
        }
        let lower = selector.to_lowercase();
        pages
            .iter()
            .find(|t| short_id(&t.id).to_lowercase() == lower)
            .map(|t| (*t).clone())
    }

    pub fn list_tabs(&self, owner: &str) -> Vec<Value> {
        let g = self.inner.lock().unwrap();
        let current = g.owners.get(owner).and_then(|o| o.current.as_deref());
        let mut items: Vec<(bool, Value)> = Vec::new();
        for t in g.targets.values().filter(|t| t.target_type == "page") {
            let tab_owner = g
                .owners
                .iter()
                .find(|(_, os)| os.tabs.iter().any(|id| id == &t.id))
                .map(|(o, _)| o.clone());
            let is_cur = current == Some(t.id.as_str());
            let mark = if is_cur {
                "*"
            } else if tab_owner.as_deref() == Some(owner) {
                "mine"
            } else if tab_owner.is_none() && g.kind == "main" {
                "user"
            } else {
                "other"
            };
            items.push((
                is_cur,
                json!({
                    "id": t.id,
                    "shortId": short_id(&t.id),
                    "title": t.title,
                    "url": t.url,
                    "owner": tab_owner,
                    "current": is_cur,
                    "mark": mark,
                }),
            ));
        }
        items.sort_by_key(|item| Reverse(item.0));
        items.into_iter().map(|(_, v)| v).collect()
    }

    pub fn switch_tab(&self, owner: &str, selector: &str) -> MbResult<Value> {
        let target = self
            .find_target(selector)
            .ok_or_else(|| MbError::new("no_target", format!("no tab matching {selector}")))?;
        let tab_owner = self.owner_of(&target.id);
        let foreign = tab_owner.as_deref().map(|o| o != owner).unwrap_or(false);
        {
            let mut g = self.inner.lock().unwrap();
            let os = g.owners.entry(owner.to_string()).or_default();
            if !foreign && !os.tabs.iter().any(|id| id == &target.id) {
                os.tabs.push(target.id.clone());
            }
            os.current = Some(target.id.clone());
        }
        self.persist();
        let sid = short_id(&target.id);
        let title_disp = if target.title.is_empty() {
            "(untitled)"
        } else {
            &target.title
        };
        let foreign_note = if foreign {
            " (another owner's tab)"
        } else {
            ""
        };
        Ok(json!({
            "text": format!("tab {sid} now current{foreign_note} — {title_disp} {}", target.url),
            "targetId": target.id,
            "shortId": sid,
            "url": target.url,
            "title": target.title,
            "owner": tab_owner,
            "foreign": foreign,
        }))
    }

    pub async fn create_tab(
        &self,
        owner: &str,
        url: &str,
        new_window: bool,
    ) -> MbResult<(String, Arc<PageSession>)> {
        let cdp = self
            .inner
            .lock()
            .unwrap()
            .cdp
            .clone()
            .ok_or_else(|| MbError::new("chrome_down", "not connected to Chrome"))?;
        let mut params = json!({ "url": url, "background": true });
        if new_window {
            params["newWindow"] = json!(true);
        }
        let res = cdp
            .send("Target.createTarget", params, None, 15_000)
            .await?;
        let tid = res
            .get("targetId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| MbError::new("cdp_error", "Target.createTarget returned no targetId"))?
            .to_string();

        let sess = {
            let mut g = self.inner.lock().unwrap();
            g.targets.entry(tid.clone()).or_insert_with(|| TargetInfo {
                id: tid.clone(),
                target_type: "page".to_string(),
                title: String::new(),
                url: url.to_string(),
                opener_id: None,
            });
            g.pages
                .entry(tid.clone())
                .or_insert_with(|| Arc::new(PageSession::new(tid.clone(), cdp.clone())))
                .clone()
        };
        self.claim_tab(owner, &tid);
        self.persist();
        Ok((tid, sess))
    }

    pub async fn close_tab(&self, owner: &str, selector: Option<&str>) -> MbResult<Value> {
        let target_id = if let Some(sel) = selector {
            self.find_target(sel)
                .ok_or_else(|| MbError::new("no_target", format!("no tab matching {sel}")))?
                .id
        } else {
            self.current_tab(owner).ok_or_else(|| {
                MbError::new("no_target", "this session has no current tab to close")
            })?
        };

        let tab_owner = self.owner_of(&target_id);
        if tab_owner.as_deref() != Some(owner) {
            let who = tab_owner.as_deref().unwrap_or("nobody");
            return Err(MbError::new(
                "foreign_tab",
                format!(
                    "tab {} belongs to {who}; this session only closes its own tabs",
                    short_id(&target_id)
                ),
            ));
        }

        let (title, url) = self.target_title_url(&target_id);
        let cdp = self
            .inner
            .lock()
            .unwrap()
            .cdp
            .clone()
            .ok_or_else(|| MbError::new("chrome_down", "not connected to Chrome"))?;
        cdp.send(
            "Target.closeTarget",
            json!({ "targetId": target_id }),
            None,
            10_000,
        )
        .await?;

        {
            let mut g = self.inner.lock().unwrap();
            if let Some(p) = g.pages.remove(&target_id) {
                p.detach();
            }
            g.targets.remove(&target_id);
            for os in g.owners.values_mut() {
                os.tabs.retain(|id| id != &target_id);
                if os.current.as_deref() == Some(target_id.as_str()) {
                    os.current = os.tabs.last().cloned();
                }
            }
        }
        self.persist();

        let sid = short_id(&target_id);
        let desc = if !title.is_empty() {
            title.as_str()
        } else if !url.is_empty() {
            url.as_str()
        } else {
            "untitled"
        };
        Ok(json!({
            "text": format!("closed tab {sid} ({desc})"),
            "targetId": target_id,
            "shortId": sid,
            "url": url,
            "title": title,
            "owner": owner,
            "closed": true,
        }))
    }

    #[cfg(unix)]
    pub(crate) fn get_or_create_page_session(&self, target_id: &str) -> MbResult<Arc<PageSession>> {
        let mut g = self.inner.lock().unwrap();
        let cdp = g
            .cdp
            .clone()
            .ok_or_else(|| MbError::new("chrome_down", "not connected to Chrome"))?;
        let sess = g
            .pages
            .entry(target_id.to_string())
            .or_insert_with(|| Arc::new(PageSession::new(target_id.to_string(), cdp)))
            .clone();
        Ok(sess)
    }

    async fn wire_cdp(self: &Arc<Self>, client: CdpClient) -> MbResult<()> {
        {
            let daemon = self.clone();
            client.on("Target.targetCreated", move |params, _| {
                let Some(info) = params.get("targetInfo") else {
                    return;
                };
                let tid = info
                    .get("targetId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let ttype = info
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = info
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let url = info
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let opener = info
                    .get("openerId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                if tid.is_empty() {
                    return;
                }
                let mut claim_owner = None;
                {
                    let mut g = daemon.inner.lock().unwrap();
                    g.targets.insert(
                        tid.clone(),
                        TargetInfo {
                            id: tid.clone(),
                            target_type: ttype.clone(),
                            title,
                            url: url.clone(),
                            opener_id: opener.clone(),
                        },
                    );
                    if ttype == "page" {
                        if let Some(ref op) = opener {
                            for (o, os) in &g.owners {
                                if os.tabs.iter().any(|t| t == op) {
                                    claim_owner = Some(o.clone());
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(owner) = claim_owner {
                    daemon.claim_tab(&owner, &tid);
                    daemon.notify(
                        &owner,
                        format!("new tab opened ({url}) {} — now current", short_id(&tid)),
                    );
                    daemon.persist();
                }
            });
        }
        {
            let daemon = self.clone();
            client.on("Target.targetInfoChanged", move |params, _| {
                let Some(info) = params.get("targetInfo") else {
                    return;
                };
                let tid = info.get("targetId").and_then(Value::as_str).unwrap_or("");
                if tid.is_empty() {
                    return;
                }
                let mut g = daemon.inner.lock().unwrap();
                let entry = g
                    .targets
                    .entry(tid.to_string())
                    .or_insert_with(|| TargetInfo {
                        id: tid.to_string(),
                        ..Default::default()
                    });
                if let Some(t) = info.get("type").and_then(Value::as_str) {
                    entry.target_type = t.to_string();
                }
                if let Some(t) = info.get("title").and_then(Value::as_str) {
                    entry.title = t.to_string();
                }
                if let Some(u) = info.get("url").and_then(Value::as_str) {
                    entry.url = u.to_string();
                }
            });
        }
        {
            let daemon = self.clone();
            client.on("Target.targetDestroyed", move |params, _| {
                let tid = params.get("targetId").and_then(Value::as_str).unwrap_or("");
                if tid.is_empty() {
                    return;
                }
                let mut affected = Vec::new();
                {
                    let mut g = daemon.inner.lock().unwrap();
                    g.targets.remove(tid);
                    if let Some(p) = g.pages.remove(tid) {
                        p.detach();
                    }
                    for (o, os) in g.owners.iter_mut() {
                        if os.tabs.iter().any(|id| id == tid) {
                            os.tabs.retain(|id| id != tid);
                            if os.current.as_deref() == Some(tid) {
                                os.current = os.tabs.last().cloned();
                            }
                            affected.push(o.clone());
                        }
                    }
                }
                for o in affected {
                    daemon.notify(&o, format!("tab {} closed", short_id(tid)));
                }
            });
        }
        {
            let daemon = self.clone();
            client.on("Target.detachedFromTarget", move |params, _| {
                let sid = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if sid.is_empty() {
                    return;
                }
                let pages: Vec<Arc<PageSession>> = {
                    let g = daemon.inner.lock().unwrap();
                    g.pages.values().cloned().collect()
                };
                for p in pages {
                    if p.session_id().as_deref() == Some(sid) {
                        p.detach();
                    }
                }
            });
        }

        let daemon_close = self.clone();
        client.set_on_close(Some(move |reason: String| {
            let d = daemon_close.clone();
            tokio::spawn(async move {
                d.on_chrome_lost(&reason).await;
            });
        }));

        client
            .send(
                "Target.setDiscoverTargets",
                json!({ "discover": true }),
                None,
                10_000,
            )
            .await?;
        let targets_res = client
            .send("Target.getTargets", json!({}), None, 10_000)
            .await?;
        {
            let mut g = self.inner.lock().unwrap();
            g.targets.clear();
            if let Some(arr) = targets_res.get("targetInfos").and_then(Value::as_array) {
                for info in arr {
                    let tid = info
                        .get("targetId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if tid.is_empty() {
                        continue;
                    }
                    g.targets.insert(
                        tid.clone(),
                        TargetInfo {
                            id: tid,
                            target_type: info
                                .get("type")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            title: info
                                .get("title")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            url: info
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            opener_id: info
                                .get("openerId")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                    );
                }
            }
            g.cdp = Some(client);
            g.phase = "ready".to_string();
            g.reason = None;
        }
        self.restore_owners_from_disk();
        self.persist();
        Ok(())
    }

    async fn connect_main(self: &Arc<Self>) -> MbResult<()> {
        let info = main_chrome::ensure_main(None, true, main_chrome::LAUNCH_TIMEOUT_MS).await?;
        let env = P::env_map();
        let lane = format!("mbrowser-{}", self.profile);
        let endpoint =
            gateway::main_endpoint(&env, Some(&lane), Some(gateway::MAIN_LANE_TTL_S as f64))
                .await?;
        self.log(&format!(
            "connecting main via {}",
            gateway::redact(&endpoint)
        ));
        let client = CdpClient::connect(&endpoint, gateway::APPROVAL_TIMEOUT_MS).await?;
        {
            let mut g = self.inner.lock().unwrap();
            g.kind = "main".to_string();
            g.headed = true;
            g.owned = false;
            g.attach_only = false;
            g.chrome_pid = info.pid;
            g.port = info.port;
            g.user_data_dir = Some(PathBuf::from(&info.dir));
        }
        self.wire_cdp(client).await
    }

    async fn attach_external(self: &Arc<Self>) -> MbResult<()> {
        let (cdp_url, via_gateway) = {
            let g = self.inner.lock().unwrap();
            (
                g.cdp_url
                    .clone()
                    .ok_or_else(|| MbError::new("attach", "missing cdpUrl"))?,
                g.gateway_attach,
            )
        };
        let ws_url = if via_gateway {
            let env = P::env_map();
            let lane = format!("mbrowser-{}", self.profile);
            gateway::browser_endpoint(
                &env,
                &cdp_url,
                Some(&lane),
                Some(gateway::MAIN_LANE_TTL_S as f64),
            )
            .await?
        } else if cdp_url.starts_with("ws://") || cdp_url.starts_with("wss://") {
            cdp_url.clone()
        } else {
            let ver = cdp::fetch_version_url(&cdp_url, 5000).await?;
            ver.get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .ok_or_else(|| MbError::new("cdp_http", "missing webSocketDebuggerUrl"))?
                .to_string()
        };
        self.log(&format!("attaching external {}", gateway::redact(&ws_url)));
        let client = CdpClient::connect(&ws_url, 15_000).await?;
        self.wire_cdp(client).await
    }

    async fn launch_managed(self: &Arc<Self>, options: &Value) -> MbResult<()> {
        let (user_data_dir, headed, explicit_browser, req_mock, startup_s) = {
            let g = self.inner.lock().unwrap();
            let dir = g
                .user_data_dir
                .clone()
                .unwrap_or_else(|| P::profile_dir(&self.profile).unwrap());
            let explicit_b = options
                .get("browser")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    g.config
                        .as_ref()
                        .and_then(|c| c.get("browser"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            let req_mock = options
                .get("mockKeychain")
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    g.config
                        .as_ref()
                        .and_then(|c| c.get("mockKeychain"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                });
            let timeout_s = options
                .get("startupTimeout")
                .and_then(Value::as_f64)
                .unwrap_or(60.0);
            (dir, g.headed, explicit_b, req_mock, timeout_s)
        };

        // Check existing Chrome via SingletonLock first (hot daemon replacement / reuse)
        if let Some(holder_pid) = CH::singleton_lock_holder(&user_data_dir) {
            if let Some(ap) = CH::read_dev_tools_active_port(&user_data_dir) {
                if let Ok(ver) = cdp::fetch_version("127.0.0.1", ap.port, 2000).await {
                    if let Some(ws) = ver.get("webSocketDebuggerUrl").and_then(Value::as_str) {
                        if let Ok(client) = CdpClient::connect(ws, 10_000).await {
                            let prev_headed = P::read_json(&self.state_path)
                                .and_then(|s| s.get("headed").and_then(Value::as_bool));
                            {
                                let mut g = self.inner.lock().unwrap();
                                g.chrome_pid = Some(holder_pid);
                                g.port = Some(ap.port);
                                g.owned = false;
                                if let Some(h) = prev_headed {
                                    g.headed = h;
                                }
                            }
                            self.log(&format!(
                                "reused running Chrome pid={holder_pid} port={}",
                                ap.port
                            ));
                            return self.wire_cdp(client).await;
                        }
                    }
                }
            }
        }

        let cand = CH::choose_browser(explicit_browser.as_deref())?;
        let (mock_keychain, note) = CH::resolve_mock_keychain(&user_data_dir, req_mock)?;
        if let Some(n) = note {
            self.log(&n);
        }

        let mut child = CH::spawn_chrome(
            &cand.path,
            &user_data_dir,
            !headed,
            mock_keychain,
            &self.log_path,
            &[],
        )?;
        let pid = child.id();
        let (port, ws_url, _) =
            CH::wait_for_ready(&user_data_dir, &mut child, (startup_s * 1000.0) as u64).await?;
        let client = CdpClient::connect(&ws_url, 15_000).await?;
        {
            let mut g = self.inner.lock().unwrap();
            g.chrome_pid = Some(pid);
            g.port = Some(port);
            g.owned = true;
            g.browser_path = Some(cand.path);
            g.user_data_dir = Some(user_data_dir);
        }
        self.wire_cdp(client).await
    }

    async fn on_chrome_lost(self: &Arc<Self>, reason: &str) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let should_relaunch = {
            let mut g = self.inner.lock().unwrap();
            if g.phase == "chrome-down" || g.phase == "relaunching" {
                return;
            }
            g.phase = "chrome-down".to_string();
            g.reason = Some(reason.to_string());
            if let Some(c) = g.cdp.take() {
                c.close();
            }
            for p in g.pages.values() {
                p.detach();
            }
            g.pages.clear();
            g.targets.clear();
            !g.attach_only && g.kind == "managed" && !g.headed
        };
        self.log(&format!("chrome connection lost: {reason}"));
        if should_relaunch {
            let _ = self.relaunch("headless keep-alive").await;
        }
    }

    fn relaunch<'a>(
        self: &'a Arc<Self>,
        trigger: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = MbResult<()>> + Send + 'a>> {
        Box::pin(async move {
            let _guard = self.lifecycle_lock.lock().await;
            let now = now_ms();
            {
                let mut g = self.inner.lock().unwrap();
                if g.phase == "ready" && g.cdp.as_ref().map(|c| !c.is_closed()).unwrap_or(false) {
                    return Ok(());
                }
                g.failures
                    .retain(|t| now.saturating_sub(*t) <= FAILURE_WINDOW_MS);
                if g.failures.len() >= MAX_FAILURES {
                    g.phase = "chrome-down".to_string();
                    return Err(MbError::new(
                    "chrome_down",
                    format!("Chrome crashed {MAX_FAILURES} times within 10 minutes; refusing to relaunch"),
                ));
                }
                g.phase = "relaunching".to_string();
            }
            self.log(&format!("relaunching Chrome ({trigger})"));
            let mut last_err = None;
            for (attempt, &delay) in BACKOFF_MS.iter().enumerate() {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(delay)).await;
                }
                match self.launch_managed(&json!({})).await {
                    Ok(()) => {
                        let mut g = self.inner.lock().unwrap();
                        g.restarts += 1;
                        return Ok(());
                    }
                    Err(e) => {
                        self.log(&format!("relaunch attempt {} failed: {e}", attempt + 1));
                        let mut g = self.inner.lock().unwrap();
                        g.failures.push(now_ms());
                        last_err = Some(e);
                    }
                }
            }
            let mut g = self.inner.lock().unwrap();
            g.phase = "chrome-down".to_string();
            Err(last_err
                .unwrap_or_else(|| MbError::new("chrome_down", "failed to relaunch Chrome")))
        })
    }

    #[cfg(unix)]
    async fn ensure_ready(self: &Arc<Self>) -> MbResult<()> {
        let (is_ready, kind, attach_only, gw_attach) = {
            let g = self.inner.lock().unwrap();
            let ready =
                g.phase == "ready" && g.cdp.as_ref().map(|c| !c.is_closed()).unwrap_or(false);
            (ready, g.kind.clone(), g.attach_only, g.gateway_attach)
        };
        if is_ready {
            return Ok(());
        }
        if attach_only && gw_attach {
            return self.attach_external().await;
        }
        if attach_only {
            return Err(MbError::new(
                "chrome_down",
                "attached external browser is no longer reachable",
            ));
        }
        if kind == "main" {
            return self.connect_main().await;
        }
        {
            let mut g = self.inner.lock().unwrap();
            g.headed = false;
        }
        self.relaunch("lazy (next command)").await
    }

    #[cfg(unix)]
    async fn handle_request(self: &Arc<Self>, req: Value) -> MbResult<Value> {
        self.last_activity_ms.store(now_ms(), Ordering::SeqCst);
        let cmd = req
            .get("cmd")
            .and_then(Value::as_str)
            .ok_or_else(|| MbError::usage("request missing cmd"))?;
        let args = req.get("args").cloned().unwrap_or_else(|| json!({}));
        let owner = req
            .get("owner")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("cli");
        let explicit_tab = req
            .get("tab")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());

        match cmd {
            "ping" => Ok(self.describe()),
            "status" => {
                let mut desc = self.describe();
                let tabs = self.list_tabs(owner);
                let current = self.current_tab(owner);
                let (cfg, snap_refs) = {
                    let g = self.inner.lock().unwrap();
                    let refs = current
                        .as_deref()
                        .and_then(|cid| g.pages.get(cid))
                        .map(|p| p.snapshot_ref_count())
                        .unwrap_or(0);
                    (g.config.clone(), refs)
                };
                if let Some(obj) = desc.as_object_mut() {
                    obj.insert("config".into(), cfg.unwrap_or(Value::Null));
                    obj.insert("tabs".into(), Value::Array(tabs));
                    obj.insert(
                        "current".into(),
                        current.map(Value::String).unwrap_or(Value::Null),
                    );
                    obj.insert("snapshotRefs".into(), json!(snap_refs));
                }
                Ok(desc)
            }
            "shutdown" => {
                let mut keep_chrome = args
                    .get("keepChrome")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if self.inner.lock().unwrap().kind == "main"
                    || self.inner.lock().unwrap().attach_only
                {
                    keep_chrome = true;
                }
                self.keep_chrome_on_exit
                    .store(keep_chrome, Ordering::SeqCst);
                let d = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    d.shutdown_tx.notify_waiters();
                });
                Ok(json!({ "stopping": true, "keepChrome": keep_chrome }))
            }
            "set-mode" => {
                let want_headed = args.get("headed").and_then(Value::as_bool).unwrap_or(false);
                let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
                let req_owner = args.get("owner").and_then(Value::as_str).unwrap_or(owner);
                {
                    let g = self.inner.lock().unwrap();
                    if g.kind == "main" {
                        return Err(MbError::new(
                            "main_chrome",
                            "the everyday Chrome does not switch modes; keep using it as-is",
                        ));
                    }
                    if g.attach_only {
                        return Err(MbError::new(
                            "attach",
                            "cannot change mode on an attached external browser",
                        ));
                    }
                    if g.headed == want_headed {
                        return Ok(json!({
                            "mode": if want_headed { "headed" } else { "headless" },
                            "changed": false,
                            "headed": want_headed,
                        }));
                    }
                    let other_active = g
                        .owners
                        .iter()
                        .any(|(o, os)| o != req_owner && !os.tabs.is_empty());
                    if other_active && !force {
                        return Err(MbError::new(
                            "owners_active",
                            "other sessions have active tabs in this profile; pass --force to switch modes",
                        ));
                    }
                }
                let _guard = self.lifecycle_lock.lock().await;
                let (pid, port, dir, old_cdp) = {
                    let mut g = self.inner.lock().unwrap();
                    let old_cdp = g.cdp.take();
                    if let Some(ref c) = old_cdp {
                        c.clear_on_close();
                    }
                    for p in g.pages.values() {
                        p.detach();
                    }
                    g.pages.clear();
                    g.targets.clear();
                    g.headed = want_headed;
                    (
                        g.chrome_pid.take(),
                        g.port.take(),
                        g.user_data_dir.clone(),
                        old_cdp,
                    )
                };
                if let Some(c) = old_cdp {
                    c.close();
                }
                if let Some(d) = dir {
                    CH::stop_chrome(pid, port, &d).await;
                }
                self.launch_managed(&json!({})).await?;
                let new_pid = {
                    let mut g = self.inner.lock().unwrap();
                    g.restarts += 1;
                    g.chrome_pid
                };
                self.persist();
                Ok(json!({
                    "mode": if want_headed { "headed" } else { "headless" },
                    "changed": true,
                    "headed": want_headed,
                    "pid": new_pid,
                }))
            }
            "import-cookies" => {
                if self.inner.lock().unwrap().kind != "managed" {
                    return Err(MbError::usage(
                        "import-cookies only applies to managed profiles",
                    ));
                }
                self.ensure_ready().await?;
                let cdp = self
                    .inner
                    .lock()
                    .unwrap()
                    .cdp
                    .clone()
                    .ok_or_else(|| MbError::new("chrome_down", "not connected to Chrome"))?;
                let cookies = args
                    .get("cookies")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                Ok(seed::import_cookies(&cdp, &cookies).await)
            }
            _ => {
                self.ensure_ready().await?;
                let mut action_args = args;
                let mut foreign = false;
                let mut foreign_owner: Option<String> = None;

                let session = if matches!(cmd, "tabs" | "tab") {
                    None
                } else if cmd == "close" {
                    let sel = explicit_tab
                        .or_else(|| action_args.get("tab").and_then(Value::as_str))
                        .map(str::to_string);
                    if let Some(sel) = sel {
                        if let Some(obj) = action_args.as_object_mut() {
                            obj.insert("target".into(), json!(sel));
                        }
                    }
                    None
                } else if let Some(sel) = explicit_tab {
                    let target = self.find_target(sel).ok_or_else(|| {
                        MbError::new("no_target", format!("no tab matching {sel}"))
                    })?;
                    let to = self.owner_of(&target.id);
                    if to.as_deref() != Some(owner) {
                        foreign = true;
                        foreign_owner = to;
                    }
                    Some(self.get_or_create_page_session(&target.id)?)
                } else if cmd == "open" && self.current_tab(owner).is_none() {
                    let new_window = action_args
                        .get("newWindow")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let (_tid, sess) = self.create_tab(owner, "about:blank", new_window).await?;
                    if let Some(obj) = action_args.as_object_mut() {
                        obj.insert("newTab".into(), json!(false));
                        obj.insert("newWindow".into(), json!(false));
                    }
                    Some(sess)
                } else {
                    let tid = match self.current_tab(owner) {
                        Some(id) => id,
                        None => {
                            let (id, _) = self.create_tab(owner, "about:blank", false).await?;
                            self.notify(
                                owner,
                                format!("opened a dedicated background tab {}", short_id(&id)),
                            );
                            id
                        }
                    };
                    Some(self.get_or_create_page_session(&tid)?)
                };

                let mut result = if let Some(ref sess) = session {
                    let _serial = sess.queue.lock().await;
                    actions::dispatch(self, Some(sess), owner, cmd, &action_args).await?
                } else {
                    actions::dispatch(self, None, owner, cmd, &action_args).await?
                };

                let notices = self.take_notices(owner);
                if !notices.is_empty() {
                    if let Some(obj) = result.as_object_mut() {
                        obj.insert("notice".into(), json!(notices.join("; ")));
                        if let Some(t) = obj.get("text").and_then(Value::as_str) {
                            obj.insert(
                                "text".into(),
                                json!(format!("{}\n{t}", notices.join("\n"))),
                            );
                        }
                    }
                }
                if foreign {
                    if let Some(ref sess) = session {
                        let who = foreign_owner.as_deref().unwrap_or("user");
                        let note = format!(
                            "\n[note: tab {} belongs to {who}; you asked for it explicitly]",
                            short_id(&sess.target_id)
                        );
                        if let Some(obj) = result.as_object_mut() {
                            obj.insert("foreign".into(), json!(true));
                            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                                obj.insert("text".into(), json!(format!("{t}{note}")));
                            }
                        }
                    }
                }
                if let Some(ref sess) = session {
                    if let Some(dlg) = sess.dialog() {
                        let note = format!(
                            "\n[dialog open: {} — {}; use `mbrowser dialog accept|dismiss`]",
                            dlg.dialog_type,
                            serde_json::to_string(&dlg.message).unwrap_or_default()
                        );
                        if let Some(obj) = result.as_object_mut() {
                            obj.insert(
                                "dialog".into(),
                                json!({
                                    "type": dlg.dialog_type,
                                    "message": dlg.message,
                                    "url": dlg.url,
                                    "defaultPrompt": dlg.default_prompt,
                                }),
                            );
                            if let Some(t) = obj.get("text").and_then(Value::as_str) {
                                obj.insert("text".into(), json!(format!("{t}{note}")));
                            }
                        }
                    }
                }
                Ok(result)
            }
        }
    }

    async fn cleanup(self: &Arc<Self>, keep_chrome: bool) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = fs::remove_file(&self.socket_path);
        let (cdp, pid, port, dir, kind, attach_only) = {
            let mut g = self.inner.lock().unwrap();
            let cdp = g.cdp.take();
            if let Some(ref c) = cdp {
                c.clear_on_close();
            }
            for p in g.pages.values() {
                p.detach();
            }
            g.pages.clear();
            (
                cdp,
                g.chrome_pid,
                g.port,
                g.user_data_dir.clone(),
                g.kind.clone(),
                g.attach_only,
            )
        };
        if let Some(c) = cdp {
            c.close();
        }
        let really_keep = keep_chrome || kind == "main" || attach_only;
        if !really_keep {
            if let Some(d) = dir {
                CH::stop_chrome(pid, port, &d).await;
            }
        }
        if !keep_chrome || attach_only || kind == "main" {
            let _ = fs::remove_file(&self.state_path);
        }
        self.release_lock();
    }
}

pub async fn run_daemon(profile: &str) -> i32 {
    let daemon = match Daemon::new(profile.to_string()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("mbrowser-daemon: {e}");
            return 1;
        }
    };
    daemon.log(&format!(
        "daemon start pid={} version={VERSION}",
        std::process::id()
    ));

    if let Err(e) = daemon.acquire_lock() {
        daemon.log(&format!("boot failed: {}: {}", e.code, e.message));
        return 1;
    }

    let options: Value = std::env::var("MBROWSER_DAEMON_OPTIONS")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}));

    let boot_res: MbResult<()> = async {
        if profile == main_chrome::MAIN_NAME {
            daemon.connect_main().await
        } else {
            let cfg_path = P::config_path(profile)?;
            let cfg = P::read_json(&cfg_path);
            let attach_only = cfg
                .as_ref()
                .and_then(|c| c.get("attachOnly"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let cdp_url = cfg
                .as_ref()
                .and_then(|c| c.get("cdpUrl"))
                .and_then(Value::as_str)
                .map(str::to_string);
            let gateway_attach = cfg
                .as_ref()
                .and_then(|c| c.get("gateway"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let user_data_dir = cfg
                .as_ref()
                .and_then(|c| c.get("userDataDir"))
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .unwrap_or_else(|| P::profile_dir(profile).unwrap());

            {
                let mut g = daemon.inner.lock().unwrap();
                g.config = cfg;
                g.attach_only = attach_only;
                g.cdp_url = cdp_url;
                g.gateway_attach = gateway_attach;
                g.user_data_dir = Some(user_data_dir);
                g.kind = if attach_only {
                    "attach".to_string()
                } else {
                    "managed".to_string()
                };
                g.headed = options
                    .get("headed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            }

            if attach_only {
                daemon.attach_external().await
            } else {
                daemon.launch_managed(&options).await
            }
        }
    }
    .await;

    if let Err(e) = boot_res {
        daemon.log(&format!("boot failed: {}: {}", e.code, e.message));
        daemon.release_lock();
        return 1;
    }

    // Bind IPC socket
    if let Some(parent) = daemon.socket_path.parent() {
        let _ = P::ensure_dir(parent, 0o700);
    }
    let _ = fs::remove_file(&daemon.socket_path);

    #[cfg(unix)]
    let listener = {
        let old_mask = unsafe { libc::umask(0o077) };
        let res = tokio::net::UnixListener::bind(&daemon.socket_path);
        unsafe {
            libc::umask(old_mask);
        }
        match res {
            Ok(l) => {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&daemon.socket_path, fs::Permissions::from_mode(0o600));
                l
            }
            Err(e) => {
                daemon.log(&format!(
                    "boot failed: ipc: bind {}: {e}",
                    daemon.socket_path.display()
                ));
                daemon.cleanup(true).await;
                return 1;
            }
        }
    };

    // Health check loop
    let health_daemon = daemon.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(HEALTH_INTERVAL_MS));
        interval.tick().await;
        loop {
            interval.tick().await;
            if health_daemon.shutting_down.load(Ordering::SeqCst) {
                break;
            }
            let cdp = {
                let g = health_daemon.inner.lock().unwrap();
                if g.phase != "ready" {
                    continue;
                }
                g.cdp.clone()
            };
            if let Some(c) = cdp {
                if c.send("Browser.getVersion", json!({}), None, 5000)
                    .await
                    .is_err()
                {
                    health_daemon.on_chrome_lost("health check failed").await;
                }
            }
        }
    });

    // Idle retirement loop
    if idle_timeout_ms() > 0 {
        let idle_daemon = daemon.clone();
        tokio::spawn(async move {
            let budget = idle_timeout_ms();
            let mut interval = tokio::time::interval(Duration::from_millis(IDLE_CHECK_MS));
            interval.tick().await;
            loop {
                interval.tick().await;
                if idle_daemon.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                let last = idle_daemon.last_activity_ms.load(Ordering::SeqCst);
                let now = now_ms();
                if !idle_expired(last, now, budget) {
                    continue;
                }
                let idle = now.saturating_sub(last);
                let keep = {
                    let g = idle_daemon.inner.lock().unwrap();
                    idle_keeps_chrome(&g.kind, g.attach_only, g.owned, g.headed)
                };
                idle_daemon.log(&format!(
                    "idle {}s with no request; retiring (keepChrome={keep})",
                    idle / 1000
                ));
                idle_daemon
                    .keep_chrome_on_exit
                    .store(keep, Ordering::SeqCst);
                idle_daemon.shutdown_tx.notify_waiters();
                break;
            }
        });
    }

    // Signal listener
    #[cfg(unix)]
    {
        let sig_daemon = daemon.clone();
        tokio::spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut sigint =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
            tokio::select! {
                _ = async { if let Some(ref mut s) = sigterm { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
                _ = async { if let Some(ref mut s) = sigint { s.recv().await; } else { std::future::pending::<()>().await; } } => {}
            }
            sig_daemon
                .keep_chrome_on_exit
                .store(false, Ordering::SeqCst);
            sig_daemon.shutdown_tx.notify_waiters();
        });
    }

    #[cfg(unix)]
    {
        loop {
            tokio::select! {
                _ = daemon.shutdown_tx.notified() => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { continue };
                    let d = daemon.clone();
                    tokio::spawn(async move {
                        let (reader, mut writer) = stream.into_split();
                        let mut br = BufReader::new(reader);
                        let mut line = String::new();
                        loop {
                            line.clear();
                            match br.read_line(&mut line).await {
                                Ok(0) | Err(_) => break,
                                Ok(_) => {
                                    let trimmed = line.trim();
                                    if trimmed.is_empty() {
                                        continue;
                                    }
                                    let resp = match serde_json::from_str::<Value>(trimmed) {
                                        Ok(req) => {
                                            let id = req.get("id").cloned().unwrap_or(json!(0));
                                            match d.handle_request(req).await {
                                                Ok(result) => json!({ "id": id, "ok": true, "result": result }),
                                                Err(err) => {
                                                    let mut err_obj = Map::new();
                                                    err_obj.insert("code".into(), json!(err.code));
                                                    err_obj.insert("message".into(), json!(err.message));
                                                    if let Some(details) = err.details {
                                                        err_obj.insert("details".into(), details);
                                                    }
                                                    json!({ "id": id, "ok": false, "error": Value::Object(err_obj) })
                                                }
                                            }
                                        }
                                        Err(_) => json!({
                                            "id": 0,
                                            "ok": false,
                                            "error": { "code": "ipc", "message": "malformed JSON request" }
                                        }),
                                    };
                                    let mut out = serde_json::to_string(&resp).unwrap_or_default();
                                    out.push('\n');
                                    if writer.write_all(out.as_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }
            }
        }
    }

    #[cfg(not(unix))]
    {
        daemon.shutdown_tx.notified().await;
    }

    let keep = daemon.keep_chrome_on_exit.load(Ordering::SeqCst);
    daemon.cleanup(keep).await;
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_headless_chrome_this_daemon_launched_is_reclaimed_on_idle() {
        // (kind, attach_only, owned, headed) -> keep Chrome running?
        assert!(
            idle_keeps_chrome("main", false, false, true),
            "everyday Chrome"
        );
        assert!(
            idle_keeps_chrome("attach", true, false, false),
            "external Chrome"
        );
        assert!(
            idle_keeps_chrome("managed", false, false, false),
            "reused Chrome"
        );
        assert!(
            idle_keeps_chrome("managed", false, true, true),
            "visible window"
        );
        assert!(
            !idle_keeps_chrome("managed", false, true, false),
            "a headless Chrome we launched has nothing a user can lose"
        );
    }

    #[test]
    fn the_idle_budget_expires_only_after_a_full_quiet_window() {
        let budget = IDLE_TIMEOUT_MS;
        let start = 1_700_000_000_000;
        assert!(!idle_expired(start, start, budget));
        assert!(!idle_expired(start, start + budget - 1, budget));
        assert!(idle_expired(start, start + budget, budget));
        // A request arriving late in the window pushes retirement back out.
        let refreshed = start + budget - 1;
        assert!(!idle_expired(refreshed, start + budget, budget));
        assert!(idle_expired(refreshed, refreshed + budget, budget));
        // Never retire when disabled, and never trip on a backwards clock.
        assert!(!idle_expired(start, start + 10 * budget, 0));
        assert!(!idle_expired(start + budget, start, budget));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn every_request_refreshes_the_idle_clock() {
        let Ok(daemon) = Daemon::new("mbrowser-idle-test".to_string()) else {
            return;
        };
        daemon.last_activity_ms.store(1, Ordering::SeqCst);
        assert!(idle_expired(
            daemon.last_activity_ms.load(Ordering::SeqCst),
            now_ms(),
            IDLE_TIMEOUT_MS
        ));
        daemon.handle_request(json!({"cmd":"ping"})).await.unwrap();
        assert!(
            !idle_expired(
                daemon.last_activity_ms.load(Ordering::SeqCst),
                now_ms(),
                IDLE_TIMEOUT_MS
            ),
            "a single ping must keep the daemon alive for another full window"
        );
    }
}
