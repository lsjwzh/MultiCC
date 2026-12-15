use crate::cdp::{self, CdpClient};
use crate::error::{MbError, MbResult};
use crate::snapshot::{FrameInput, RefEntry};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

pub const ATTACH_TIMEOUT_MS: u64 = 15_000;
pub const AX_TIMEOUT_MS: u64 = 20_000;

#[derive(Debug, Clone)]
pub struct DialogInfo {
    pub dialog_type: String,
    pub message: String,
    pub url: String,
    pub default_prompt: String,
}

#[derive(Debug, Clone, Default)]
pub struct RefRegistry {
    pub refs: HashMap<String, RefEntry>,
    pub loader_id: Option<String>,
    pub stale: bool,
}

#[derive(Debug, Default)]
pub struct PageState {
    pub session_id: Option<String>,
    pub loader_id: Option<String>,
    pub dialog: Option<DialogInfo>,
    pub registry: Option<RefRegistry>,
    pub enabled_domains: HashSet<String>,
    pub listener_ids: Vec<(String, u64)>,
}

pub struct PageSession {
    pub target_id: String,
    pub cdp: CdpClient,
    pub state: Arc<Mutex<PageState>>,
    pub queue: tokio::sync::Mutex<()>,
}

impl PageSession {
    pub fn new(target_id: String, cdp: CdpClient) -> Self {
        Self {
            target_id,
            cdp,
            state: Arc::new(Mutex::new(PageState::default())),
            queue: tokio::sync::Mutex::new(()),
        }
    }

    pub fn session_id(&self) -> Option<String> {
        self.state.lock().ok().and_then(|s| s.session_id.clone())
    }

    pub fn loader_id(&self) -> Option<String> {
        self.state.lock().ok().and_then(|s| s.loader_id.clone())
    }

    pub fn dialog(&self) -> Option<DialogInfo> {
        self.state.lock().ok().and_then(|s| s.dialog.clone())
    }

    pub fn clear_dialog(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.dialog = None;
        }
    }

    pub fn snapshot_ref_count(&self) -> usize {
        self.state
            .lock()
            .ok()
            .and_then(|s| s.registry.as_ref().map(|r| r.refs.len()))
            .unwrap_or(0)
    }

    pub fn detach(&self) {
        let listeners = if let Ok(mut s) = self.state.lock() {
            s.session_id = None;
            s.enabled_domains.clear();
            s.dialog = None;
            if let Some(ref mut reg) = s.registry {
                reg.stale = true;
            }
            std::mem::take(&mut s.listener_ids)
        } else {
            Vec::new()
        };
        for (method, id) in listeners {
            self.cdp.off(&method, id);
        }
    }

    pub async fn ensure_attached(&self) -> MbResult<String> {
        if let Some(sid) = self.session_id() {
            return Ok(sid);
        }
        let res = self
            .cdp
            .send(
                "Target.attachToTarget",
                json!({ "targetId": self.target_id, "flatten": true }),
                None,
                ATTACH_TIMEOUT_MS,
            )
            .await?;
        let sid = res
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                MbError::new(
                    "attach_failed",
                    "Target.attachToTarget returned no sessionId",
                )
            })?
            .to_string();

        self.on_attached(&sid).await?;
        Ok(sid)
    }

    async fn on_attached(&self, sid: &str) -> MbResult<()> {
        let mut listeners = Vec::new();
        {
            let sid_match = sid.to_string();
            let state = self.state.clone();
            let cdp_clone = self.cdp.clone();
            listeners.push(
                self.cdp
                    .on("Page.javascriptDialogOpening", move |params, ev_sid| {
                        if ev_sid.as_deref() != Some(sid_match.as_str()) {
                            return;
                        }
                        let dtype = params
                            .get("type")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let info = DialogInfo {
                            dialog_type: dtype.clone(),
                            message: params
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            url: params
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            default_prompt: params
                                .get("defaultPrompt")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                        };
                        if let Ok(mut s) = state.lock() {
                            s.dialog = Some(info);
                        }
                        if dtype == "beforeunload" {
                            let c = cdp_clone.clone();
                            let sid_bg = sid_match.clone();
                            tokio::spawn(async move {
                                let _ = c
                                    .send(
                                        "Page.handleJavaScriptDialog",
                                        json!({ "accept": true }),
                                        Some(&sid_bg),
                                        5000,
                                    )
                                    .await;
                            });
                        }
                    }),
            );
        }
        {
            let sid_match = sid.to_string();
            let state = self.state.clone();
            listeners.push(
                self.cdp
                    .on("Page.javascriptDialogClosed", move |_params, ev_sid| {
                        if ev_sid.as_deref() != Some(sid_match.as_str()) {
                            return;
                        }
                        if let Ok(mut s) = state.lock() {
                            s.dialog = None;
                        }
                    }),
            );
        }
        {
            let sid_match = sid.to_string();
            let state = self.state.clone();
            listeners.push(self.cdp.on("Page.frameNavigated", move |params, ev_sid| {
                if ev_sid.as_deref() != Some(sid_match.as_str()) {
                    return;
                }
                let frame = params.get("frame");
                let has_parent = frame
                    .and_then(|f| f.get("parentId"))
                    .and_then(Value::as_str)
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);
                if !has_parent {
                    let lid = frame
                        .and_then(|f| f.get("loaderId"))
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if let Ok(mut s) = state.lock() {
                        if lid.is_some() {
                            s.loader_id = lid;
                        }
                        if let Some(ref mut reg) = s.registry {
                            reg.stale = true;
                        }
                    }
                }
            }));
        }

        if let Ok(mut s) = self.state.lock() {
            s.session_id = Some(sid.to_string());
            s.listener_ids = listeners;
        }

        for domain in ["Page", "Runtime", "DOM"] {
            let _ = self
                .cdp
                .send(
                    &format!("{domain}.enable"),
                    json!({}),
                    Some(sid),
                    ATTACH_TIMEOUT_MS,
                )
                .await;
            if let Ok(mut s) = self.state.lock() {
                s.enabled_domains.insert(domain.to_string());
            }
        }
        let _ = self
            .cdp
            .send(
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
                Some(sid),
                5000,
            )
            .await;
        let _ = self
            .cdp
            .send(
                "Page.setLifecycleEventsEnabled",
                json!({ "enabled": true }),
                Some(sid),
                5000,
            )
            .await;
        if let Ok(tree) = self
            .cdp
            .send("Page.getFrameTree", json!({}), Some(sid), 10_000)
            .await
        {
            let lid = tree
                .get("frameTree")
                .and_then(|ft| ft.get("frame"))
                .and_then(|f| f.get("loaderId"))
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Ok(mut s) = self.state.lock() {
                s.loader_id = lid;
            }
        }
        Ok(())
    }

    pub async fn ensure_domain(&self, domain: &str) -> MbResult<()> {
        let already = self
            .state
            .lock()
            .ok()
            .map(|s| s.enabled_domains.contains(domain))
            .unwrap_or(false);
        if already {
            return Ok(());
        }
        self.send(&format!("{domain}.enable"), json!({}), ATTACH_TIMEOUT_MS)
            .await?;
        if let Ok(mut s) = self.state.lock() {
            s.enabled_domains.insert(domain.to_string());
        }
        Ok(())
    }

    pub async fn send(&self, method: &str, params: Value, timeout_ms: u64) -> MbResult<Value> {
        let sid = self.ensure_attached().await?;
        match self
            .cdp
            .send(method, params.clone(), Some(&sid), timeout_ms)
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if cdp::is_session_gone(&e.message) => {
                self.detach();
                let sid2 = self.ensure_attached().await?;
                self.cdp.send(method, params, Some(&sid2), timeout_ms).await
            }
            Err(e) => Err(e),
        }
    }

    pub async fn page_info(&self, fallback_title: &str, fallback_url: &str) -> (String, String) {
        let res = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "({title: document.title, href: location.href})",
                    "returnByValue": true
                }),
                8000,
            )
            .await;
        if let Ok(v) = res {
            if let Some(obj) = v
                .get("result")
                .and_then(|r| r.get("value"))
                .and_then(Value::as_object)
            {
                let title = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_title)
                    .to_string();
                let href = obj
                    .get("href")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_url)
                    .to_string();
                return (title, href);
            }
        }
        (fallback_title.to_string(), fallback_url.to_string())
    }

    pub async fn collect_frames(&self) -> MbResult<(Vec<Value>, Vec<FrameInput>)> {
        let _ = self.ensure_domain("Accessibility").await;
        let main_res = self
            .send("Accessibility.getFullAXTree", json!({}), AX_TIMEOUT_MS)
            .await?;
        let main_nodes = main_res
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut present_frames: HashSet<String> = HashSet::new();
        for node in &main_nodes {
            if let Some(fid) = node.get("frameId").and_then(Value::as_str) {
                present_frames.insert(fid.to_string());
            }
        }

        let mut child_frames: Vec<(String, String, String)> = Vec::new();
        if let Ok(tree) = self.send("Page.getFrameTree", json!({}), 10_000).await {
            if let Some(root) = tree.get("frameTree") {
                collect_child_frames(root, &mut child_frames, false);
            }
        }

        let mut frames = Vec::new();
        for (fid, name, url) in child_frames {
            if present_frames.contains(&fid) {
                continue;
            }
            match self
                .send(
                    "Accessibility.getFullAXTree",
                    json!({ "frameId": fid }),
                    AX_TIMEOUT_MS,
                )
                .await
            {
                Ok(res) => {
                    let nodes = res
                        .get("nodes")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    if !nodes.is_empty() {
                        frames.push(FrameInput {
                            name,
                            url,
                            nodes,
                            cross_origin: false,
                        });
                    } else {
                        frames.push(FrameInput {
                            name,
                            url,
                            nodes: Vec::new(),
                            cross_origin: true,
                        });
                    }
                }
                Err(_) => {
                    frames.push(FrameInput {
                        name,
                        url,
                        nodes: Vec::new(),
                        cross_origin: true,
                    });
                }
            }
        }
        Ok((main_nodes, frames))
    }

    pub fn normalize_ref(ref_id: &str) -> &str {
        ref_id.strip_prefix('@').unwrap_or(ref_id)
    }

    /// Register a healed element entry in the active ref registry. When
    /// `preferred_ref` is provided (e.g. a recipe step's saved `@e3`), the
    /// healed node is cached under that ref key so subsequent runs can achieve
    /// deterministic `cacheHit` resolution on the same page.
    pub fn register_healed_ref(&self, preferred_ref: Option<&str>, entry: RefEntry) -> String {
        let mut guard = self.state.lock().unwrap();
        let cur_loader = guard.loader_id.clone();
        let reg = guard.registry.get_or_insert_with(|| RefRegistry {
            refs: HashMap::new(),
            loader_id: cur_loader.clone(),
            stale: false,
        });
        reg.stale = false;
        reg.loader_id = cur_loader;
        if let Some(pref) = preferred_ref
            .map(Self::normalize_ref)
            .filter(|s| !s.is_empty())
        {
            reg.refs.insert(pref.to_string(), entry);
            return pref.to_string();
        }
        let mut idx = reg.refs.len() + 1;
        loop {
            let candidate = format!("h{idx}");
            if !reg.refs.contains_key(&candidate) {
                reg.refs.insert(candidate.clone(), entry);
                return candidate;
            }
            idx += 1;
        }
    }

    pub fn register_temp_ref(&self, entry: RefEntry) -> String {
        self.register_healed_ref(None, entry)
    }

    /// Resolve a cached ref strictly without triggering AX re-resolution.
    /// Used by `recipe run` to distinguish cache hits from self-healed lookups.
    pub async fn resolve_ref_cached_only(&self, ref_id: &str) -> MbResult<RefEntry> {
        let key = Self::normalize_ref(ref_id);
        let entry = {
            let guard = self.state.lock().unwrap();
            let Some(reg) = guard.registry.as_ref() else {
                return Err(MbError::new(
                    "stale_ref",
                    "No snapshot yet — run `mbrowser snapshot` first",
                ));
            };
            let Some(entry) = reg.refs.get(ref_id).or_else(|| reg.refs.get(key)).cloned() else {
                return Err(MbError::new(
                    "stale_ref",
                    format!("Unknown ref {ref_id}. Take a new snapshot"),
                ));
            };
            if reg.stale || reg.loader_id != guard.loader_id {
                return Err(MbError::new(
                    "stale_ref",
                    format!("Stale ref {ref_id}. Take a new snapshot"),
                ));
            }
            entry
        };

        self.send(
            "DOM.resolveNode",
            json!({ "backendNodeId": entry.backend_dom_node_id }),
            8000,
        )
        .await
        .map_err(|_| MbError::new("stale_ref", format!("Stale ref {ref_id}")))?;
        Ok(entry)
    }

    pub async fn resolve_ref(&self, ref_id: &str) -> MbResult<RefEntry> {
        let norm_key = Self::normalize_ref(ref_id);
        let (lookup_key, entry, need_re_resolve) = {
            let guard = self.state.lock().unwrap();
            let Some(reg) = guard.registry.as_ref() else {
                return Err(MbError::new(
                    "stale_ref",
                    "No snapshot yet — run `mbrowser snapshot` first",
                ));
            };
            let (lk, entry) = if let Some(e) = reg.refs.get(ref_id) {
                (ref_id.to_string(), e.clone())
            } else if let Some(e) = reg.refs.get(norm_key) {
                (norm_key.to_string(), e.clone())
            } else {
                return Err(MbError::new(
                    "stale_ref",
                    format!("Unknown ref {ref_id}. Take a new snapshot"),
                ));
            };
            let stale = reg.stale || reg.loader_id != guard.loader_id;
            (lk, entry, stale)
        };

        if !need_re_resolve
            && self
                .send(
                    "DOM.resolveNode",
                    json!({ "backendNodeId": entry.backend_dom_node_id }),
                    8000,
                )
                .await
                .is_ok()
        {
            return Ok(entry);
        }

        let params = match &entry.frame_id {
            Some(fid) => json!({ "frameId": fid }),
            None => json!({}),
        };
        let tree = self
            .send("Accessibility.getFullAXTree", params, AX_TIMEOUT_MS)
            .await
            .map_err(|_| {
                MbError::new(
                    "stale_ref",
                    format!("Unknown or stale ref {ref_id} — take a new snapshot"),
                )
            })?;
        let nodes = tree
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let matched: Vec<i64> = nodes
            .iter()
            .filter_map(|n| {
                let bid = n.get("backendDOMNodeId").and_then(Value::as_i64)?;
                if crate::snapshot::role_of(n) == entry.role
                    && crate::snapshot::name_of(n) == entry.name
                {
                    Some(bid)
                } else {
                    None
                }
            })
            .collect();

        let Some(&new_bid) = matched.get(entry.nth) else {
            return Err(MbError::new(
                "stale_ref",
                format!("Unknown or stale ref {ref_id} — take a new snapshot"),
            ));
        };

        let mut updated = entry;
        updated.backend_dom_node_id = new_bid;
        if let Ok(mut guard) = self.state.lock() {
            let cur_loader = guard.loader_id.clone();
            if let Some(ref mut reg) = guard.registry {
                if let Some(slot) = reg.refs.get_mut(&lookup_key) {
                    slot.backend_dom_node_id = new_bid;
                }
                reg.stale = false;
                reg.loader_id = cur_loader;
            }
        }
        Ok(updated)
    }
}

fn collect_child_frames(node: &Value, out: &mut Vec<(String, String, String)>, include_self: bool) {
    if include_self {
        if let Some(f) = node.get("frame") {
            let fid = f
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = f
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let url = f
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !fid.is_empty() {
                out.push((fid, name, url));
            }
        }
    }
    if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
        for c in children {
            collect_child_frames(c, out, true);
        }
    }
}
