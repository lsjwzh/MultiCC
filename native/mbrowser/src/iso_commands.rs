use crate::client;
use crate::error::{MbError, MbResult};
use crate::isolation::{self, IsoEnvironment, RouteDecision};
use crate::paths as P;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use url::Url;

const READ_COMMANDS: &[&str] = &["open", "tabs", "text", "snapshot"];
const MAX_ORIGINS: usize = 12;

fn describe_env(entry: &IsoEnvironment) -> String {
    let note_part = entry
        .note
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    let mut parts = vec![
        entry.env_ref.clone(),
        format!("account: {}{note_part}", entry.account),
    ];
    if let Some(ref egress) = entry.egress {
        parts.push(format!("egress={egress}"));
    }
    let ctrl_label = match entry.control.as_str() {
        "read" => "read-only",
        other => other,
    };
    parts.push(format!("control={ctrl_label}"));
    if entry.running {
        parts.push("running".to_string());
    } else {
        parts.push("stopped".to_string());
    }
    if !entry.sites.is_empty() {
        let top: Vec<String> = entry
            .sites
            .iter()
            .take(5)
            .map(|s| format!("{} ({}v/{}c)", s.site, s.visits, s.cookies))
            .collect();
        parts.push(format!("sites: {}", top.join(", ")));
    }
    parts.join("  ")
}

fn format_route(decision: &RouteDecision) -> String {
    let mut lines = vec![format!(
        "route {} (site {}): {} — {}",
        decision.host,
        decision.site,
        decision.choice.as_deref().unwrap_or("ambiguous"),
        decision.reason
    )];
    for c in &decision.candidates {
        let notes = c
            .note
            .as_deref()
            .map(|n| format!(" ({n})"))
            .unwrap_or_default();
        let egress = c
            .egress
            .as_deref()
            .map(|n| format!(" egress={n}"))
            .unwrap_or_default();
        lines.push(format!(
            "  -p {}  account: {}{notes}{egress}  control={}  visits={} cookies={}",
            c.env_ref, c.account, c.control, c.visits, c.cookies
        ));
    }
    lines.join("\n")
}

pub async fn envs_command(filter: Option<&str>) -> MbResult<Value> {
    let list = isolation::list_environments().await?;
    let mut route_out: Option<RouteDecision> = None;
    let filtered: Vec<&IsoEnvironment> = if let Some(target) = filter.filter(|s| !s.is_empty()) {
        let decision = isolation::route_target(target, &list, "main")?;
        let site = decision.site.clone();
        route_out = Some(decision);
        list.iter()
            .filter(|e| e.sites.iter().any(|s| s.site == site))
            .collect()
    } else {
        list.iter().collect()
    };

    let mut lines: Vec<String> = filtered.iter().map(|e| describe_env(e)).collect();
    if let Some(ref rd) = route_out {
        lines.push(format_route(rd));
    }
    let text = if lines.is_empty() {
        "(no isolation environments)".to_string()
    } else {
        lines.join("\n")
    };
    let public_envs: Vec<Value> = filtered.iter().map(|e| e.public_json()).collect();
    Ok(json!({
        "text": text,
        "environments": public_envs,
        "route": route_out,
    }))
}

pub async fn route_command(target: &str) -> MbResult<Value> {
    let list = isolation::list_environments().await?;
    let decision = isolation::route_target(target, &list, "main")?;
    let text = format_route(&decision);
    Ok(json!({
        "text": text,
        "host": decision.host,
        "site": decision.site,
        "choice": decision.choice,
        "kind": decision.kind,
        "control": decision.control,
        "candidates": decision.candidates,
        "reason": decision.reason,
    }))
}

pub struct AutoRouteOutcome {
    pub profile: Option<String>,
    pub note: Option<String>,
    pub warning: Option<String>,
}

pub async fn auto_route(url: &str) -> MbResult<AutoRouteOutcome> {
    let list = match isolation::list_environments().await {
        Ok(l) => l,
        Err(e) if e.code == "multicc_unavailable" => {
            return Ok(AutoRouteOutcome {
                profile: None,
                note: None,
                warning: Some(format!("isolation routing skipped: {}", e.message)),
            });
        }
        Err(e) => return Err(e),
    };
    let decision = match isolation::route_target(url, &list, "main") {
        Ok(d) => d,
        Err(_) => {
            return Ok(AutoRouteOutcome {
                profile: None,
                note: None,
                warning: None,
            })
        }
    };
    let owner = isolation::session_owner();
    match decision.kind.as_str() {
        "ambiguous" => {
            let msg = format!(
                "{}\n(or -p main to use the everyday Chrome for it)",
                format_route(&decision)
            );
            Err(MbError::new("route_ambiguous", msg))
        }
        "isolation" => {
            let choice = decision.choice.clone().unwrap();
            let acct = decision
                .candidates
                .first()
                .map(|c| format!(" ({})", c.account))
                .unwrap_or_default();
            isolation::write_sticky_route(&owner, Some(&choice));
            Ok(AutoRouteOutcome {
                profile: Some(choice.clone()),
                note: Some(format!("[routed to {choice}{acct} — {}]", decision.reason)),
                warning: None,
            })
        }
        _ => {
            isolation::write_sticky_route(&owner, None);
            Ok(AutoRouteOutcome {
                profile: None,
                note: None,
                warning: None,
            })
        }
    }
}

pub fn sticky_profile() -> Option<String> {
    isolation::read_sticky_route(&isolation::session_owner())
}

pub async fn start_env(raw_ref: &str, url: Option<&str>) -> MbResult<Value> {
    let entry = isolation::resolve_environment(raw_ref).await?;
    if entry.running {
        return Ok(json!({
            "text": format!("{} is already running (control={})", entry.env_ref, entry.control),
            "environment": entry.public_json(),
            "launched": false,
            "plugin": Value::Null,
        }));
    }
    let mut input = json!({ "id": entry.id });
    if let Some(u) = url.filter(|s| !s.is_empty()) {
        input["url"] = json!(u);
    }
    let plugin_out = isolation::run_plugin(&entry.plugin_id, "launch", Some(input)).await?;
    let updated = isolation::resolve_environment(raw_ref)
        .await
        .unwrap_or(entry);
    Ok(json!({
        "text": format!("started {} ({}) — control={}", updated.env_ref, updated.account, updated.control),
        "environment": updated.public_json(),
        "launched": true,
        "plugin": plugin_out,
    }))
}

pub async fn status_env(raw_ref: &str) -> MbResult<Value> {
    let entry = isolation::resolve_environment(raw_ref).await?;
    Ok(json!({
        "text": describe_env(&entry),
        "environment": entry.public_json(),
    }))
}

pub async fn stop_env(raw_ref: &str) -> MbResult<Value> {
    let entry = isolation::resolve_environment(raw_ref).await?;
    let dname = isolation::daemon_name(&entry.plugin_id, &entry.id);
    if client::ping_once(&dname).await.is_some() {
        let _ = client::shutdown_once(&dname, true).await;
        if let Ok(sock) = P::socket_path(&dname) {
            let _ = client::wait_for_socket_gone(&sock, 5_000).await;
        }
    }
    let owner = isolation::session_owner();
    if isolation::read_sticky_route(&owner).as_deref() == Some(entry.env_ref.as_str()) {
        isolation::write_sticky_route(&owner, None);
    }
    Ok(json!({
        "text": format!("stopped mbrowser daemon for {} (isolation browser left running)", entry.env_ref),
        "stopped": [entry.env_ref],
    }))
}

async fn ensure_attach_daemon(entry: &IsoEnvironment) -> MbResult<String> {
    let dname = isolation::daemon_name(&entry.plugin_id, &entry.id);
    let (cdp_url, via_gateway) = match entry.control.as_str() {
        "agent" => (
            entry.ws_url.clone().ok_or_else(|| {
                MbError::new("iso_unavailable", "agent environment missing pipe wsUrl")
            })?,
            true,
        ),
        "cdp" => {
            let port = entry
                .port
                .ok_or_else(|| MbError::new("iso_unavailable", "cdp environment missing port"))?;
            (format!("http://127.0.0.1:{port}"), false)
        }
        _ => {
            return Err(MbError::new(
                "iso_unavailable",
                format!(
                    "environment {} cannot attach (control={})",
                    entry.env_ref, entry.control
                ),
            ))
        }
    };

    let cfg_path = P::config_path(&dname)?;
    let existing_cfg = P::read_json(&cfg_path);
    let changed = existing_cfg
        .as_ref()
        .map(|c| {
            c.get("cdpUrl").and_then(Value::as_str) != Some(cdp_url.as_str())
                || c.get("gateway").and_then(Value::as_bool) != Some(via_gateway)
        })
        .unwrap_or(true);

    if changed {
        if client::ping_once(&dname).await.is_some() {
            let _ = client::shutdown_once(&dname, true).await;
            if let Ok(sock) = P::socket_path(&dname) {
                let _ = client::wait_for_socket_gone(&sock, 5_000).await;
            }
        }
        let cfg = json!({
            "profile": dname,
            "attachOnly": true,
            "cdpUrl": cdp_url,
            "gateway": via_gateway,
            "userDataDir": entry.user_data_dir,
            "isoRef": entry.env_ref,
        });
        P::write_json(&cfg_path, &cfg)?;
    }

    Ok(dname)
}

fn read_state_path(dname: &str) -> std::path::PathBuf {
    P::run_dir().join(format!("{dname}-read.json"))
}

#[derive(Debug, Default)]
struct ReadBridgeState {
    origins: Vec<String>,
    pages: HashMap<String, String>,
    current: Option<String>,
}

fn load_read_state(dname: &str) -> ReadBridgeState {
    let Some(v) = P::read_json(&read_state_path(dname)) else {
        return ReadBridgeState::default();
    };
    let origins = v
        .get("origins")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let pages = v
        .get("pages")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, val)| Some((k.clone(), val.as_str()?.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let current = v.get("current").and_then(Value::as_str).map(str::to_string);
    ReadBridgeState {
        origins,
        pages,
        current,
    }
}

fn save_read_state(dname: &str, st: &ReadBridgeState) {
    let mut origins = st.origins.clone();
    if origins.len() > MAX_ORIGINS {
        origins = origins[origins.len() - MAX_ORIGINS..].to_vec();
    }
    let val = json!({
        "origins": origins,
        "pages": st.pages,
        "current": st.current,
    });
    let _ = P::write_json(&read_state_path(dname), &val);
}

fn validate_strict_https_url(raw: &str) -> MbResult<(String, String)> {
    let parsed = Url::parse(raw.trim()).map_err(|_| {
        MbError::new(
            "iso_url_rejected",
            format!("read-only isolation bridge only accepts clean https:// URLs without port/query/hash/userinfo: {raw}"),
        )
    })?;
    if parsed.scheme() != "https"
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(MbError::new(
            "iso_url_rejected",
            format!("read-only isolation bridge only accepts clean https:// URLs without port/query/hash/userinfo: {raw}"),
        ));
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| MbError::new("iso_url_rejected", format!("URL missing host: {raw}")))?;
    Ok((parsed.to_string(), format!("https://{host}")))
}

async fn call_read_bridge(
    entry: &IsoEnvironment,
    mut payload: Map<String, Value>,
) -> MbResult<Value> {
    payload.insert("protocol".into(), json!("multicc-browser-read-v1"));
    payload.insert("requestId".into(), json!(P::uuid_v4()));
    payload.insert("profileId".into(), json!(entry.id));
    if let Some(ref rev) = entry.source_revision {
        payload.insert("sourceRevision".into(), rev.clone());
    }
    let resp = isolation::run_plugin(
        &entry.plugin_id,
        "browser-read",
        Some(Value::Object(payload)),
    )
    .await
    .map_err(|e| {
        if e.code == "plugin_error" {
            MbError::new("iso_read_failed", e.message)
        } else {
            e
        }
    })?;
    if resp.get("available") == Some(&Value::Bool(false)) {
        let reason = resp.get("reason").and_then(Value::as_str).unwrap_or("");
        if reason == "session_upgrade_required" {
            return Err(MbError::new(
                "iso_restart_required",
                format!(
                    "{} was launched by an older plugin version; please close and restart it from the plugin UI",
                    entry.env_ref
                ),
            ));
        }
        return Err(MbError::new(
            "iso_unavailable",
            format!("{} read bridge unavailable ({reason})", entry.env_ref),
        ));
    }
    Ok(resp)
}

async fn run_read_only_command(
    entry: &IsoEnvironment,
    command: &str,
    args: &Value,
    tab: Option<&str>,
    domain_flag: Option<&str>,
) -> MbResult<Value> {
    if !READ_COMMANDS.contains(&command) {
        return Err(MbError::new(
            "iso_read_only",
            format!(
                "{} is a read-only environment (only open, tabs, text, snapshot are available). Do not redo it in the everyday Chrome; ask the user to act in this window or restart it from the isolation plugin.",
                entry.env_ref
            ),
        ));
    }
    let dname = isolation::daemon_name(&entry.plugin_id, &entry.id);
    let mut state = load_read_state(&dname);

    let status_origins = if state.origins.is_empty() {
        vec!["https://example.com".to_string()]
    } else {
        state.origins.clone()
    };
    let mut status_req = Map::new();
    status_req.insert("action".into(), json!("status"));
    status_req.insert("origins".into(), json!(status_origins));
    let status = call_read_bridge(entry, status_req).await?;
    let instance_id = status
        .get("instanceId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    match command {
        "open" => {
            let raw = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| MbError::usage("open needs a URL"))?;
            let (clean_url, origin) = validate_strict_https_url(raw)?;
            let mut req = Map::new();
            req.insert("action".into(), json!("open-page"));
            req.insert("url".into(), json!(clean_url));
            req.insert("origins".into(), json!([origin]));
            if !instance_id.is_empty() {
                req.insert("expectedInstanceId".into(), json!(instance_id));
            }
            let out = call_read_bridge(entry, req).await?;
            let target_id = out
                .get("targetId")
                .or_else(|| out.get("page").and_then(|p| p.get("targetId")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let title = out
                .get("title")
                .or_else(|| out.get("page").and_then(|p| p.get("title")))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !state.origins.contains(&origin) {
                state.origins.push(origin.clone());
            }
            if !target_id.is_empty() {
                state.pages.insert(target_id.clone(), origin);
                state.current = Some(target_id.clone());
            }
            save_read_state(&dname, &state);
            let title_disp = if title.is_empty() {
                "(untitled)"
            } else {
                &title
            };
            Ok(json!({
                "text": format!("open {clean_url} ({}, read-only environment) — {title_disp}", entry.env_ref),
                "targetId": target_id,
                "url": clean_url,
                "title": title,
                "readOnly": true,
            }))
        }
        "tabs" => {
            let mut origins = state.origins.clone();
            if let Some(dflag) = domain_flag {
                for part in dflag.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    let host = isolation::host_of(part)?;
                    let o = format!("https://{host}");
                    if !origins.contains(&o) {
                        origins.push(o);
                    }
                }
            }
            if origins.is_empty() {
                return Err(MbError::usage(
                    "tabs on a read-only isolation environment needs --domain DOMAIN (or open a page first)",
                ));
            }
            let mut req = Map::new();
            req.insert("action".into(), json!("pages"));
            req.insert("origins".into(), json!(origins));
            if !instance_id.is_empty() {
                req.insert("expectedInstanceId".into(), json!(instance_id));
            }
            let out = call_read_bridge(entry, req).await?;
            let pages = out
                .get("pages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for p in &pages {
                if let (Some(tid), Some(u)) = (
                    p.get("targetId").and_then(Value::as_str),
                    p.get("url").and_then(Value::as_str),
                ) {
                    if let Ok(parsed) = Url::parse(u) {
                        if let Some(h) = parsed.host_str() {
                            state.pages.insert(tid.to_string(), format!("https://{h}"));
                        }
                    }
                }
            }
            state.origins = origins;
            save_read_state(&dname, &state);
            let lines: Vec<String> = pages
                .iter()
                .map(|p| {
                    let tid = p.get("targetId").and_then(Value::as_str).unwrap_or("");
                    let short = &tid[..tid.len().min(8)];
                    let mark = if state.current.as_deref() == Some(tid) {
                        "*"
                    } else {
                        " "
                    };
                    let title = p
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("(untitled)");
                    let url = p.get("url").and_then(Value::as_str).unwrap_or("");
                    format!("{short} {mark} {title} — {url}")
                })
                .collect();
            Ok(json!({
                "text": if lines.is_empty() { "(no matching tabs)".to_string() } else { lines.join("\n") },
                "tabs": pages,
                "readOnly": true,
            }))
        }
        "text" | "snapshot" => {
            let target_id = if let Some(sel) = tab.filter(|s| !s.is_empty()) {
                let lower = sel.to_lowercase();
                state
                    .pages
                    .keys()
                    .find(|k| {
                        *k == sel || k.starts_with(sel) || k.to_lowercase().starts_with(&lower)
                    })
                    .cloned()
                    .unwrap_or_else(|| sel.to_string())
            } else {
                state.current.clone().ok_or_else(|| {
                    MbError::new(
                        "no_target",
                        "no current page in this read-only isolation environment; run `open` or pass --tab",
                    )
                })?
            };
            let origins: Vec<String> = state
                .pages
                .get(&target_id)
                .map(|o| vec![o.clone()])
                .unwrap_or_else(|| state.origins.clone());
            let mut req = Map::new();
            req.insert("action".into(), json!("read-page"));
            req.insert("targetId".into(), json!(target_id));
            req.insert("origins".into(), json!(origins));
            if !instance_id.is_empty() {
                req.insert("expectedInstanceId".into(), json!(instance_id));
            }
            let out = call_read_bridge(entry, req).await?;
            let max_chars = args
                .get("maxChars")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                })
                .unwrap_or(20_000) as usize;
            let page_obj = out.get("page").unwrap_or(&out);
            let raw_text = page_obj
                .get("text")
                .or_else(|| page_obj.get("content"))
                .or_else(|| out.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let title = page_obj
                .get("title")
                .or_else(|| out.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let url = page_obj
                .get("url")
                .or_else(|| out.get("url"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let total_chars = raw_text.chars().count();
            let (body, truncated) = if total_chars > max_chars {
                let head: String = raw_text.chars().take(max_chars).collect();
                (format!("{head}\n[...TRUNCATED at {max_chars} chars]"), true)
            } else {
                (raw_text.to_string(), false)
            };
            let text = if command == "snapshot" {
                let title_disp = if title.is_empty() {
                    "(untitled)"
                } else {
                    title
                };
                format!(
                    "page: {title_disp} — {url}  [{}, read-only: page text, no element refs]\n{body}",
                    entry.env_ref
                )
            } else {
                body
            };
            Ok(json!({
                "text": text,
                "url": url,
                "title": title,
                "chars": total_chars,
                "truncated": truncated,
                "readOnly": true,
            }))
        }
        _ => unreachable!(),
    }
}

pub async fn run_page_command(
    raw_ref: &str,
    command: &str,
    args: Value,
    tab: Option<&str>,
    domain_flag: Option<&str>,
) -> MbResult<Value> {
    let entry = isolation::resolve_environment(raw_ref).await?;
    if !entry.running || entry.control == "stopped" {
        return Err(MbError::new(
            "iso_not_running",
            format!(
                "isolation environment {} ({}) is not running; ask the user before running `mbrowser start {}`",
                entry.env_ref, entry.account, entry.env_ref
            ),
        ));
    }
    if entry.control == "read" {
        return run_read_only_command(&entry, command, &args, tab, domain_flag).await;
    }
    let dname = ensure_attach_daemon(&entry).await?;
    client::call(&dname, command, args, tab, None, None, None).await
}
