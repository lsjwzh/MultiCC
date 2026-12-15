use crate::daemon::Daemon;
use crate::error::{MbError, MbResult};
use crate::keys;
use crate::page_session::{PageSession, RefRegistry};
use crate::policy::{self, Policy};
use crate::recipe::{self, SemanticAnchor};
use crate::secrets;
use crate::snapshot::{self, RefEntry, SnapshotOptions};
use crate::webmcp;
use base64::Engine;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::path::Path;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PAGE_COMMANDS: &[&str] = &[
    "snapshot",
    "open",
    "click",
    "type",
    "press",
    "select",
    "hover",
    "scroll",
    "upload",
    "screenshot",
    "text",
    "eval",
    "wait",
    "back",
    "forward",
    "reload",
    "tabs",
    "tab",
    "close",
    "dialog",
    "batch",
    "tools",
    "call-tool",
    "fill-secret",
    "assert",
];

pub fn normalize_url(input: &str) -> MbResult<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(MbError::usage("open needs a URL"));
    }
    let lower = trimmed.to_lowercase();
    if lower.starts_with("localhost")
        || lower.starts_with("127.0.0.1")
        || lower.starts_with("[::1]")
    {
        return Ok(format!("http://{trimmed}"));
    }
    static SCHEME_RE: OnceLock<Regex> = OnceLock::new();
    let scheme_re = SCHEME_RE.get_or_init(|| Regex::new(r"^[A-Za-z][A-Za-z0-9+.-]*:").unwrap());
    static WIN_DRIVE_RE: OnceLock<Regex> = OnceLock::new();
    let win_drive_re = WIN_DRIVE_RE.get_or_init(|| Regex::new(r"^[A-Za-z]:[\\/]").unwrap());
    if scheme_re.is_match(trimmed) && !win_drive_re.is_match(trimmed) {
        return Ok(trimmed.to_string());
    }
    static DOMAIN_RE: OnceLock<Regex> = OnceLock::new();
    let domain_re =
        DOMAIN_RE.get_or_init(|| Regex::new(r"(?i)^[\w.-]+\.[a-z]{2,}(:\d+)?([/?#]|$)").unwrap());
    if domain_re.is_match(trimmed) {
        return Ok(format!("https://{trimmed}"));
    }
    let p = Path::new(trimmed);
    if p.is_absolute() && p.exists() {
        if let Ok(u) = url::Url::from_file_path(p) {
            return Ok(u.to_string());
        }
    }
    Ok(trimmed.to_string())
}

fn short_id(target_id: &str) -> &str {
    &target_id[..target_id.len().min(8)]
}

async fn page_info_synced(daemon: &Daemon, session: &PageSession) -> (String, String) {
    let (ft, fu) = daemon.target_title_url(&session.target_id);
    let (title, url) = session.page_info(&ft, &fu).await;
    daemon.update_target_title_url(&session.target_id, &title, &url);
    (title, url)
}

async fn wait_for_load(session: &PageSession, timeout_ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if let Ok(v) = session
            .send(
                "Runtime.evaluate",
                json!({ "expression": "document.readyState", "returnByValue": true }),
                5000,
            )
            .await
        {
            if v.get("result")
                .and_then(|r| r.get("value"))
                .and_then(Value::as_str)
                == Some("complete")
            {
                return true;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn viewport_metrics(session: &PageSession) -> (f64, f64, f64, f64) {
    if let Ok(v) = session
        .send(
            "Runtime.evaluate",
            json!({
                "expression": "({w:window.innerWidth,h:window.innerHeight,sx:window.scrollX,sy:window.scrollY})",
                "returnByValue": true
            }),
            5000,
        )
        .await
    {
        if let Some(obj) = v.get("result").and_then(|r| r.get("value")).and_then(Value::as_object) {
            let w = obj.get("w").and_then(Value::as_f64).unwrap_or(1440.0);
            let h = obj.get("h").and_then(Value::as_f64).unwrap_or(900.0);
            let sx = obj.get("sx").and_then(Value::as_f64).unwrap_or(0.0);
            let sy = obj.get("sy").and_then(Value::as_f64).unwrap_or(0.0);
            return (w, h, sx, sy);
        }
    }
    (1440.0, 900.0, 0.0, 0.0)
}

async fn resolve_remote_object(session: &PageSession, backend_node_id: i64) -> MbResult<String> {
    let res = session
        .send(
            "DOM.resolveNode",
            json!({ "backendNodeId": backend_node_id }),
            8000,
        )
        .await?;
    res.get("object")
        .and_then(|o| o.get("objectId"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| MbError::new("stale_ref", "element is no longer attached to DOM"))
}

async fn call_on_node(
    session: &PageSession,
    backend_node_id: i64,
    fn_decl: &str,
    arguments: Vec<Value>,
    user_gesture: bool,
) -> MbResult<Value> {
    let object_id = resolve_remote_object(session, backend_node_id).await?;
    let res = session
        .send(
            "Runtime.callFunctionOn",
            json!({
                "objectId": object_id,
                "functionDeclaration": fn_decl,
                "arguments": arguments,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": user_gesture,
            }),
            15_000,
        )
        .await?;
    if let Some(ex) = res.get("exceptionDetails") {
        let msg = ex
            .get("exception")
            .and_then(|e| e.get("description"))
            .or_else(|| ex.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("JS exception");
        return Err(MbError::new("js_error", msg));
    }
    Ok(res
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

#[derive(Debug, Clone)]
struct ClickPoint {
    x: f64,
    y: f64,
    source: &'static str,
}

fn quad_area_center(q: &[f64]) -> (f64, f64, f64) {
    if q.len() < 8 {
        return (0.0, 0.0, 0.0);
    }
    let (x0, y0, x1, y1, x2, y2, x3, y3) = (q[0], q[1], q[2], q[3], q[4], q[5], q[6], q[7]);
    let area = 0.5
        * ((x0 * y1 - x1 * y0) + (x1 * y2 - x2 * y1) + (x2 * y3 - x3 * y2) + (x3 * y0 - x0 * y3))
            .abs();
    let cx = (x0 + x1 + x2 + x3) / 4.0;
    let cy = (y0 + y1 + y2 + y3) / 4.0;
    (area, cx, cy)
}

async fn clickable_point(session: &PageSession, backend_node_id: i64) -> Option<ClickPoint> {
    let (vw, vh, sx, sy) = viewport_metrics(session).await;
    if let Ok(res) = session
        .send(
            "DOM.getContentQuads",
            json!({ "backendNodeId": backend_node_id }),
            10_000,
        )
        .await
    {
        if let Some(quads) = res.get("quads").and_then(Value::as_array) {
            let mut best: Option<(f64, f64, f64)> = None;
            for qv in quads {
                if let Some(arr) = qv.as_array() {
                    let nums: Vec<f64> = arr.iter().filter_map(Value::as_f64).collect();
                    let (area, cx, cy) = quad_area_center(&nums);
                    if area > 0.0 && best.map(|b| area > b.0).unwrap_or(true) {
                        best = Some((area, cx, cy));
                    }
                }
            }
            if let Some((_, cx, cy)) = best {
                let x = cx - sx;
                let y = cy - sy;
                if x >= 0.0 && x < vw && y >= 0.0 && y < vh {
                    return Some(ClickPoint {
                        x,
                        y,
                        source: "quads",
                    });
                }
            }
        }
    }

    if let Ok(val) = call_on_node(
        session,
        backend_node_id,
        "function(){ const r = this.getBoundingClientRect(); return {x: r.left + r.width/2, y: r.top + r.height/2, w: r.width, h: r.height}; }",
        vec![],
        false,
    )
    .await
    {
        let w = val.get("w").and_then(Value::as_f64).unwrap_or(0.0);
        let h = val.get("h").and_then(Value::as_f64).unwrap_or(0.0);
        if w > 0.0 && h > 0.0 {
            let x = val.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = val.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            return Some(ClickPoint {
                x,
                y,
                source: "rect",
            });
        }
    }
    None
}

async fn rect_of(session: &PageSession, backend_node_id: i64) -> Option<(f64, f64, f64, f64)> {
    let val = call_on_node(
        session,
        backend_node_id,
        "function(){ const r = this.getBoundingClientRect(); return {x: r.left + window.scrollX, y: r.top + window.scrollY, w: r.width, h: r.height}; }",
        vec![],
        false,
    )
    .await
    .ok()?;
    let w = val.get("w").and_then(Value::as_f64).unwrap_or(0.0);
    let h = val.get("h").and_then(Value::as_f64).unwrap_or(0.0);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((
        val.get("x").and_then(Value::as_f64).unwrap_or(0.0),
        val.get("y").and_then(Value::as_f64).unwrap_or(0.0),
        w,
        h,
    ))
}

async fn mouse_at(
    session: &PageSession,
    x: f64,
    y: f64,
    button: &str,
    click_count: u32,
) -> MbResult<()> {
    let buttons = if button == "right" { 2 } else { 1 };
    session
        .send(
            "Input.dispatchMouseEvent",
            json!({ "type": "mouseMoved", "x": x, "y": y }),
            10_000,
        )
        .await?;
    session
        .send(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mousePressed",
                "x": x,
                "y": y,
                "button": button,
                "buttons": buttons,
                "clickCount": click_count
            }),
            10_000,
        )
        .await?;
    session
        .send(
            "Input.dispatchMouseEvent",
            json!({
                "type": "mouseReleased",
                "x": x,
                "y": y,
                "button": button,
                "buttons": 0,
                "clickCount": click_count
            }),
            10_000,
        )
        .await?;
    Ok(())
}

async fn press_chord(session: &PageSession, key: &str) -> MbResult<keys::Chord> {
    let chord = keys::parse_chord(key)?;
    let down_type = if chord.text.is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    session
        .send(
            "Input.dispatchKeyEvent",
            keys::key_event_params(&chord, down_type),
            10_000,
        )
        .await?;
    session
        .send(
            "Input.dispatchKeyEvent",
            keys::key_event_params(&chord, "keyUp"),
            10_000,
        )
        .await?;
    Ok(chord)
}

fn num_arg(args: &Value, key: &str) -> Option<f64> {
    match args.get(key) {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn usize_arg(args: &Value, key: &str) -> Option<usize> {
    num_arg(args, key)
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as usize)
}

pub async fn dispatch(
    daemon: &Arc<Daemon>,
    session: Option<&Arc<PageSession>>,
    owner: &str,
    command: &str,
    args: &Value,
) -> MbResult<Value> {
    let pol = Policy::load()?;
    match command {
        "tabs" | "tab" | "close" => {
            pol.check_command(command)?;
            dispatch_tab_command(daemon, owner, command, args).await
        }
        "batch" => {
            pol.check_command("batch")?;
            let session = session
                .ok_or_else(|| MbError::new("no_tab", "command batch requires an active tab"))?;
            run_batch(daemon, session, owner, args, &pol).await
        }
        "recipe-run" => {
            pol.check_command("recipe")?;
            let session = session.ok_or_else(|| {
                MbError::new("no_tab", "command recipe run requires an active tab")
            })?;
            run_recipe(daemon, session, owner, args, &pol).await
        }
        _ => {
            let session = session.ok_or_else(|| {
                MbError::new(
                    "no_tab",
                    format!("command {command} requires an active tab"),
                )
            })?;
            dispatch_single_step(daemon, session, owner, command, args, &pol).await
        }
    }
}

async fn dispatch_tab_command(
    daemon: &Arc<Daemon>,
    owner: &str,
    command: &str,
    args: &Value,
) -> MbResult<Value> {
    match command {
        "tabs" => {
            let list = daemon.list_tabs(owner);
            let lines: Vec<String> = list
                .iter()
                .map(|t| {
                    let sid = t.get("shortId").and_then(Value::as_str).unwrap_or("");
                    let mark = t.get("mark").and_then(Value::as_str).unwrap_or("");
                    let title = t
                        .get("title")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("(untitled)");
                    let url = t.get("url").and_then(Value::as_str).unwrap_or("");
                    let tab_owner = t.get("owner").and_then(Value::as_str).unwrap_or("");
                    if !tab_owner.is_empty() {
                        format!("{sid} {mark} {title} — {url} [{tab_owner}]")
                    } else {
                        format!("{sid} {mark} {title} — {url}")
                    }
                })
                .collect();
            let text = if lines.is_empty() {
                "(no tabs)".to_string()
            } else {
                lines.join("\n")
            };
            Ok(json!({ "text": text, "tabs": list }))
        }
        "tab" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("tab needs a target id (from `mbrowser tabs`)"))?;
            daemon.switch_tab(owner, target)
        }
        "close" => {
            let target = args
                .get("target")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            daemon.close_tab(owner, target).await
        }
        _ => Err(MbError::usage(format!("unknown tab command: {command}"))),
    }
}

async fn enforce_step_policy(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    command: &str,
    args: &Value,
    pol: &Policy,
) -> MbResult<()> {
    pol.check_command(command)?;
    if command == "assert"
        && args
            .get("js")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty())
    {
        pol.check_command("eval")?;
    }
    if pol.is_unrestricted() {
        return Ok(());
    }
    if command == "open" {
        if let Some(raw_url) = args.get("url").and_then(Value::as_str) {
            let url = normalize_url(raw_url)?;
            pol.check_navigation_url(&url, "open")?;
        }
        return Ok(());
    }
    let (_, current_url) = page_info_synced(daemon, session).await;
    if command == "fill-secret" {
        return pol.check_secret_fill(&current_url);
    }
    if command == "call-tool" {
        let tool_name = args
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let read_only = if !tool_name.is_empty() {
            webmcp::is_tool_read_only(session, tool_name).await
        } else {
            false
        };
        return pol.check_page_action("call-tool", &current_url, !read_only);
    }
    pol.check_page_action(command, &current_url, policy::is_mutating_command(command))
}

async fn dispatch_single_step(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    owner: &str,
    command: &str,
    args: &Value,
    pol: &Policy,
) -> MbResult<Value> {
    enforce_step_policy(daemon, session, command, args, pol).await?;
    dispatch_page(daemon, session, owner, command, args).await
}

async fn dispatch_page(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    owner: &str,
    command: &str,
    args: &Value,
) -> MbResult<Value> {
    match command {
        "snapshot" => {
            let (title, url) = page_info_synced(daemon, session).await;
            let (main_nodes, frames) = session.collect_frames().await?;
            let interactive = args
                .get("interactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let max_chars = usize_arg(args, "maxChars");
            let tab_short = short_id(&session.target_id).to_string();
            let out = snapshot::render_snapshot(
                &main_nodes,
                &frames,
                &SnapshotOptions {
                    interactive,
                    max_chars,
                    page: title.clone(),
                    url: url.clone(),
                    tab: Some(tab_short),
                    header: true,
                },
            );
            let ref_count = out.refs.len();
            if let Ok(mut st) = session.state.lock() {
                let lid = st.loader_id.clone();
                st.registry = Some(RefRegistry {
                    refs: out.refs,
                    loader_id: lid,
                    stale: false,
                });
            }
            Ok(json!({
                "text": out.text,
                "refs": ref_count,
                "lines": out.lines,
                "truncated": out.truncated,
                "url": url,
                "title": title,
            }))
        }
        "open" => {
            let raw_url = args
                .get("url")
                .and_then(Value::as_str)
                .ok_or_else(|| MbError::usage("open needs a URL"))?;
            let url = normalize_url(raw_url)?;
            let new_tab = args.get("newTab").and_then(Value::as_bool).unwrap_or(false);
            let new_window = args
                .get("newWindow")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if new_tab || new_window {
                let (tid, new_sess) = daemon.create_tab(owner, &url, new_window).await?;
                let _ = wait_for_load(&new_sess, 15_000).await;
                let (title, final_url) = page_info_synced(daemon, &new_sess).await;
                let kind = if new_window { "window" } else { "tab" };
                let sid = short_id(&tid);
                let title_disp = if title.is_empty() {
                    "(untitled)"
                } else {
                    &title
                };
                return Ok(json!({
                    "text": format!("open {url} in a new background {kind} {sid} — {title_disp}"),
                    "targetId": tid,
                    "shortId": sid,
                    "url": if final_url.is_empty() { url } else { final_url },
                    "title": title,
                    "owner": owner,
                    "newTab": true,
                    "newWindow": new_window,
                }));
            }

            session
                .send("Page.navigate", json!({ "url": url }), 30_000)
                .await?;
            let loaded = wait_for_load(session, 30_000).await;
            let (title, after_url) = page_info_synced(daemon, session).await;
            let mut text = format!("open {url}");
            if !loaded {
                text.push_str(" (load timed out; page may still be loading)");
            }
            if !after_url.is_empty() && after_url != url {
                text.push_str(&format!(" (redirected to {after_url})"));
            }
            let title_disp = if title.is_empty() {
                "(untitled)"
            } else {
                &title
            };
            text.push_str(&format!(" — {title_disp}"));
            Ok(json!({
                "text": text,
                "url": if after_url.is_empty() { url } else { after_url },
                "title": title,
                "loaded": loaded,
            }))
        }
        "click" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let xy = match (num_arg(args, "x"), num_arg(args, "y")) {
                (Some(x), Some(y)) if x.is_finite() && y.is_finite() => Some((x, y)),
                _ => None,
            };
            if ref_id.is_none() && xy.is_none() {
                return Err(MbError::usage("click needs a REF or --xy X Y"));
            }
            let double = args.get("double").and_then(Value::as_bool).unwrap_or(false);
            let right = args.get("right").and_then(Value::as_bool).unwrap_or(false);
            let button = if right { "right" } else { "left" };
            let (_, before_url) = page_info_synced(daemon, session).await;

            let (point, label) = if let Some(rid) = ref_id {
                let entry = session.resolve_ref(rid).await?;
                let _ = session
                    .send(
                        "DOM.scrollIntoViewIfNeeded",
                        json!({ "backendNodeId": entry.backend_dom_node_id }),
                        10_000,
                    )
                    .await;
                if let Some(pt) = clickable_point(session, entry.backend_dom_node_id).await {
                    (pt, format!("click {rid}"))
                } else {
                    let js = if right {
                        "function(){ this.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true })); }"
                    } else {
                        "function(){ this.click(); }"
                    };
                    call_on_node(session, entry.backend_dom_node_id, js, vec![], true).await?;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    let (_, after_url) = page_info_synced(daemon, session).await;
                    let mut text =
                        format!("click {rid}: no visible box, used the js-click fallback");
                    if !after_url.is_empty() && after_url != before_url {
                        text.push_str(&format!(" — {after_url}"));
                    }
                    return Ok(json!({
                        "text": text,
                        "fallback": "js-click",
                        "url": after_url,
                    }));
                }
            } else {
                let (x, y) = xy.unwrap();
                (
                    ClickPoint { x, y, source: "xy" },
                    format!("click --xy {},{}", x.round() as i64, y.round() as i64),
                )
            };

            mouse_at(session, point.x, point.y, button, 1).await?;
            if double {
                mouse_at(session, point.x, point.y, button, 2).await?;
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            let (_, after_url) = page_info_synced(daemon, session).await;
            let navigated = !after_url.is_empty() && after_url != before_url;
            let rx = point.x.round() as i64;
            let ry = point.y.round() as i64;
            let mut text = format!("{label} ok at {rx},{ry}");
            if point.source == "rect" {
                text.push_str(" (rect fallback)");
            }
            if navigated {
                text.push_str(&format!(" — navigated to {after_url}"));
            }
            Ok(json!({
                "text": text,
                "url": after_url,
                "navigated": navigated,
                "point": { "x": point.x, "y": point.y, "source": point.source },
            }))
        }
        "type" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("type needs REF and TEXT"))?;
            let text_to_type = args.get("text").and_then(Value::as_str).unwrap_or("");
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let submit = args.get("submit").and_then(Value::as_bool).unwrap_or(false);

            let entry = session.resolve_ref(ref_id).await?;
            if session
                .send(
                    "DOM.focus",
                    json!({ "backendNodeId": entry.backend_dom_node_id }),
                    8000,
                )
                .await
                .is_err()
            {
                let _ = call_on_node(
                    session,
                    entry.backend_dom_node_id,
                    "function(){ this.focus(); }",
                    vec![],
                    true,
                )
                .await;
            }

            if clear {
                let is_ce = call_on_node(
                    session,
                    entry.backend_dom_node_id,
                    "function(){ return Boolean(this.isContentEditable); }",
                    vec![],
                    false,
                )
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
                if is_ce {
                    let _ = call_on_node(
                        session,
                        entry.backend_dom_node_id,
                        "function(){ const r = document.createRange(); r.selectNodeContents(this); const s = window.getSelection(); s.removeAllRanges(); s.addRange(r); }",
                        vec![],
                        true,
                    )
                    .await;
                    let _ = press_chord(session, "Backspace").await;
                } else {
                    let _ = call_on_node(
                        session,
                        entry.backend_dom_node_id,
                        "function(){ const proto = this.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const d = Object.getOwnPropertyDescriptor(proto, 'value'); if (d && d.set) d.set.call(this, ''); else this.value = ''; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); }",
                        vec![],
                        true,
                    )
                    .await;
                }
            }

            if !text_to_type.is_empty() {
                session
                    .send("Input.insertText", json!({ "text": text_to_type }), 15_000)
                    .await?;
            }
            if submit {
                press_chord(session, "Enter").await?;
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            let (_, url) = page_info_synced(daemon, session).await;
            let chars_str = if text_to_type.is_empty() {
                "no text".to_string()
            } else {
                format!("{} chars", text_to_type.chars().count())
            };
            let mut flags_note = Vec::new();
            if clear {
                flags_note.push("cleared");
            }
            if submit {
                flags_note.push("submitted");
            }
            let suffix = if flags_note.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags_note.join(", "))
            };
            let url_part = if url.is_empty() {
                String::new()
            } else {
                format!(" — {url}")
            };
            Ok(json!({
                "text": format!("type {ref_id} ok ({chars_str}){suffix}{url_part}"),
                "url": url,
            }))
        }
        "press" => {
            let key = args
                .get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("press needs a key name"))?;
            let chord = press_chord(session, key).await?;
            let cmds = chord
                .commands
                .as_ref()
                .map(|c| format!(", {}", c.join(",")))
                .unwrap_or_default();
            Ok(json!({
                "text": format!("press {key} ok (modifiers={}{cmds})", chord.modifiers),
                "chord": chord,
            }))
        }
        "select" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("select needs REF and VALUE"))?;
            let value = args.get("value").and_then(Value::as_str).unwrap_or("");
            let entry = session.resolve_ref(ref_id).await?;
            let res = call_on_node(
                session,
                entry.backend_dom_node_id,
                "function(wanted){ const tag = (this.tagName || '').toUpperCase(); if (tag !== 'SELECT') return { unsupported: true, tag }; const opts = Array.from(this.options || []); let idx = opts.findIndex(o => o.value === wanted); if (idx < 0) idx = opts.findIndex(o => (o.textContent || '').trim() === wanted); if (idx < 0) idx = opts.findIndex(o => (o.label || '').trim() === wanted); if (idx < 0) return { error: 'no_option' }; this.selectedIndex = idx; opts[idx].selected = true; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return { ok: true, value: opts[idx].value, text: (opts[idx].textContent || '').trim() }; }",
                vec![json!({ "value": value })],
                true,
            )
            .await?;
            if res.get("unsupported") == Some(&Value::Bool(true)) {
                let tag = res
                    .get("tag")
                    .or_else(|| res.get("role"))
                    .and_then(Value::as_str)
                    .unwrap_or("element");
                return Err(MbError::new(
                    "unsupported",
                    format!("select requires a <select> element (got <{tag}>)"),
                ));
            }
            if let Some(err) = res.get("error").and_then(Value::as_str) {
                if err == "unsupported" {
                    let tag = res.get("tag").and_then(Value::as_str).unwrap_or("element");
                    return Err(MbError::new(
                        "unsupported",
                        format!("select requires a <select> element (got <{tag}>)"),
                    ));
                }
                return Err(MbError::new(
                    "no_option",
                    format!("no option matching {:?} in {ref_id}", value),
                ));
            }
            let chosen = res.get("value").and_then(Value::as_str).unwrap_or(value);
            let label = res.get("text").and_then(Value::as_str).unwrap_or("");
            let lbl_part = if !label.is_empty() && label != chosen {
                format!(" ({label})")
            } else {
                String::new()
            };
            Ok(json!({
                "text": format!("select {ref_id} = {}{lbl_part}", serde_json::to_string(chosen).unwrap_or_default()),
                "value": chosen,
            }))
        }
        "hover" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("hover needs a REF"))?;
            let entry = session.resolve_ref(ref_id).await?;
            let _ = session
                .send(
                    "DOM.scrollIntoViewIfNeeded",
                    json!({ "backendNodeId": entry.backend_dom_node_id }),
                    10_000,
                )
                .await;
            let pt = clickable_point(session, entry.backend_dom_node_id)
                .await
                .ok_or_else(|| {
                    MbError::new("not_visible", format!("{ref_id} has no visible box"))
                })?;
            session
                .send(
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": pt.x, "y": pt.y }),
                    10_000,
                )
                .await?;
            Ok(json!({
                "text": format!("hover {ref_id} ok at {},{}", pt.x.round() as i64, pt.y.round() as i64),
                "point": { "x": pt.x, "y": pt.y, "source": pt.source },
            }))
        }
        "scroll" => {
            let dir = args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("down");
            let px = num_arg(args, "px").unwrap_or(600.0);
            let (dx, dy) = match dir {
                "up" => (0.0, -px),
                "down" => (0.0, px),
                "left" => (-px, 0.0),
                "right" => (px, 0.0),
                _ => (0.0, px),
            };
            let (x, y) = if let Some(rid) = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let entry = session.resolve_ref(rid).await?;
                let pt = clickable_point(session, entry.backend_dom_node_id)
                    .await
                    .ok_or_else(|| {
                        MbError::new("not_visible", format!("{rid} has no visible box"))
                    })?;
                (pt.x, pt.y)
            } else {
                let (vw, vh, _, _) = viewport_metrics(session).await;
                (vw / 2.0, vh / 2.0)
            };

            if session
                .send(
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": "mouseWheel",
                        "x": x,
                        "y": y,
                        "deltaX": dx,
                        "deltaY": dy
                    }),
                    10_000,
                )
                .await
                .is_err()
            {
                let _ = session
                    .send(
                        "Runtime.evaluate",
                        json!({ "expression": format!("window.scrollBy({dx}, {dy})") }),
                        5000,
                    )
                    .await;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let pos = session
                .send(
                    "Runtime.evaluate",
                    json!({
                        "expression": "({x: Math.round(window.scrollX), y: Math.round(window.scrollY)})",
                        "returnByValue": true
                    }),
                    5000,
                )
                .await
                .ok()
                .and_then(|v| v.get("result").and_then(|r| r.get("value")).cloned());
            let pos_str = pos
                .as_ref()
                .and_then(|p| {
                    Some(format!(
                        "{},{}",
                        p.get("x")?.as_i64()?,
                        p.get("y")?.as_i64()?
                    ))
                })
                .unwrap_or_else(|| "unknown".to_string());
            Ok(json!({
                "text": format!("scroll ok (deltaX={dx}, deltaY={dy}); scroll={pos_str}"),
                "position": pos,
            }))
        }
        "upload" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("upload needs REF and at least one FILE"))?;
            let files_raw: Vec<String> = args
                .get("files")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if files_raw.is_empty() {
                return Err(MbError::usage("upload needs at least one FILE"));
            }
            let mut resolved = Vec::with_capacity(files_raw.len());
            for f in &files_raw {
                let p = Path::new(f);
                let abs = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    std::env::current_dir().unwrap_or_default().join(p)
                };
                if !abs.is_file() {
                    return Err(MbError::usage(format!("file not found: {f}")));
                }
                resolved.push(abs.to_string_lossy().into_owned());
            }
            let entry = session.resolve_ref(ref_id).await?;
            let is_file_input = call_on_node(
                session,
                entry.backend_dom_node_id,
                "function(){ return this.tagName === 'INPUT' && this.type === 'file'; }",
                vec![],
                false,
            )
            .await
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
            if !is_file_input {
                return Err(MbError::new(
                    "unsupported",
                    format!("{ref_id} is not an <input type=\"file\">"),
                ));
            }
            session
                .send(
                    "DOM.setFileInputFiles",
                    json!({
                        "files": resolved,
                        "backendNodeId": entry.backend_dom_node_id,
                    }),
                    15_000,
                )
                .await?;
            let plural = if resolved.len() == 1 { "file" } else { "files" };
            Ok(json!({
                "text": format!("upload {ref_id} ok ({} {plural})", resolved.len()),
                "files": resolved,
            }))
        }
        "screenshot" => {
            let out_path = if let Some(out) = args
                .get("out")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let p = Path::new(out);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    std::env::current_dir().unwrap_or_default().join(p)
                }
            } else {
                let ts = chrono::Utc::now()
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                    .replace([':', '.'], "-");
                std::env::temp_dir().join(format!("mbrowser-{}-{ts}.png", daemon.profile))
            };

            let mut params = json!({ "format": "png" });
            let full = args.get("full").and_then(Value::as_bool).unwrap_or(false);
            if let Some(rid) = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let entry = session.resolve_ref(rid).await?;
                let (x, y, w, h) = rect_of(session, entry.backend_dom_node_id)
                    .await
                    .ok_or_else(|| {
                        MbError::new("not_visible", format!("{rid} has no visible box"))
                    })?;
                params["clip"] = json!({
                    "x": x,
                    "y": y,
                    "width": w.max(1.0),
                    "height": h.max(1.0),
                    "scale": 1
                });
                params["captureBeyondViewport"] = json!(true);
            } else if full {
                let metrics = session
                    .send("Page.getLayoutMetrics", json!({}), 10_000)
                    .await
                    .unwrap_or_else(|_| json!({}));
                let cs = metrics
                    .get("cssContentSize")
                    .or_else(|| metrics.get("contentSize"));
                let w = cs
                    .and_then(|c| c.get("width"))
                    .and_then(Value::as_f64)
                    .unwrap_or(1440.0);
                let h = cs
                    .and_then(|c| c.get("height"))
                    .and_then(Value::as_f64)
                    .unwrap_or(900.0);
                params["clip"] = json!({
                    "x": 0,
                    "y": 0,
                    "width": w.max(1.0),
                    "height": h.max(1.0),
                    "scale": 1
                });
                params["captureBeyondViewport"] = json!(true);
            }

            let res = session
                .send("Page.captureScreenshot", params, 30_000)
                .await?;
            let b64 = res
                .get("data")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    MbError::new(
                        "screenshot_failed",
                        "Page.captureScreenshot returned no image data",
                    )
                })?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| {
                    MbError::new("screenshot_failed", format!("decode png base64: {e}"))
                })?;
            if let Some(parent) = out_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&out_path, &bytes)
                .map_err(|e| MbError::new("io", format!("write {}: {e}", out_path.display())))?;
            let target_str = out_path.to_string_lossy().into_owned();
            Ok(json!({
                "text": target_str,
                "path": target_str,
                "bytes": bytes.len(),
            }))
        }
        "text" => {
            let max_chars = usize_arg(args, "maxChars").unwrap_or(8000);
            let full = if let Some(rid) = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let entry = session.resolve_ref(rid).await?;
                let val = call_on_node(
                    session,
                    entry.backend_dom_node_id,
                    "function(){ return String(this.innerText || this.value || ''); }",
                    vec![],
                    false,
                )
                .await?;
                val.as_str().unwrap_or("").to_string()
            } else {
                let res = session
                    .send(
                        "Runtime.evaluate",
                        json!({
                            "expression": "document.body ? document.body.innerText : \"\"",
                            "returnByValue": true
                        }),
                        15_000,
                    )
                    .await?;
                if let Some(ex) = res.get("exceptionDetails") {
                    let msg = ex
                        .get("exception")
                        .and_then(|e| e.get("description"))
                        .or_else(|| ex.get("text"))
                        .and_then(Value::as_str)
                        .unwrap_or("JS exception");
                    return Err(MbError::new("js_error", msg));
                }
                res.get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string()
            };
            let total_chars = full.chars().count();
            let (text, truncated) = if total_chars > max_chars {
                let head: String = full.chars().take(max_chars).collect();
                (format!("{head}\n[...TRUNCATED at {max_chars} chars]"), true)
            } else {
                (full, false)
            };
            Ok(json!({
                "text": text,
                "chars": total_chars,
                "truncated": truncated,
            }))
        }
        "eval" => {
            let source = args
                .get("js")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("eval needs a JS expression"))?;
            let mut res = session
                .send(
                    "Runtime.evaluate",
                    json!({
                        "expression": source,
                        "returnByValue": true,
                        "awaitPromise": true,
                        "userGesture": false
                    }),
                    30_000,
                )
                .await?;
            if let Some(ex) = res.get("exceptionDetails") {
                let msg = ex
                    .get("exception")
                    .and_then(|e| e.get("description"))
                    .or_else(|| ex.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if msg.to_lowercase().contains("illegal return statement") {
                    res = session
                        .send(
                            "Runtime.evaluate",
                            json!({
                                "expression": format!("(async()=>{{{source}}})()"),
                                "returnByValue": true,
                                "awaitPromise": true,
                                "userGesture": false
                            }),
                            30_000,
                        )
                        .await?;
                }
            }
            if let Some(ex) = res.get("exceptionDetails") {
                let msg = ex
                    .get("exception")
                    .and_then(|e| e.get("description"))
                    .or_else(|| ex.get("text"))
                    .and_then(Value::as_str)
                    .unwrap_or("JS exception");
                return Err(MbError::new("js_error", msg));
            }
            let r = res.get("result").cloned().unwrap_or_else(|| json!({}));
            let val = r.get("value").cloned().unwrap_or(Value::Null);
            let rtype = r.get("type").and_then(Value::as_str).unwrap_or("undefined");
            let text = match &val {
                Value::String(s) => s.clone(),
                _ => serde_json::to_string(&val).unwrap_or_else(|_| "undefined".to_string()),
            };
            Ok(json!({
                "text": text,
                "value": val,
                "type": rtype,
                "expression": source,
            }))
        }
        "wait" => {
            let timeout_s = num_arg(args, "timeout").unwrap_or(15.0);
            let timeout_ms = (timeout_s.max(0.1) * 1000.0) as u64;
            let ms = num_arg(args, "ms").map(|v| v.max(0.0) as u64);
            let want_text = args
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let want_sel = args
                .get("selector")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let want_load = args.get("load").and_then(Value::as_bool).unwrap_or(false);
            let want_idle = args.get("idle").and_then(Value::as_bool).unwrap_or(false);
            let quiet_ms = num_arg(args, "quietMs").unwrap_or(500.0).max(50.0) as u64;

            if ms.is_none() && want_text.is_none() && want_sel.is_none() && !want_load && !want_idle
            {
                return Err(MbError::usage(
                    "wait needs at least one condition (--text, --selector, --load, --idle, or --ms)",
                ));
            }

            let mut wanted: Vec<String> = Vec::new();
            if let Some(m) = ms {
                wanted.push(format!("{m}ms"));
                tokio::time::sleep(Duration::from_millis(m)).await;
            }
            if let Some(t) = want_text {
                wanted.push(format!("text {t}"));
            }
            if let Some(sel) = want_sel {
                wanted.push(format!("selector {sel}"));
            }
            if want_load {
                wanted.push("load".to_string());
            }
            if want_idle {
                wanted.push("idle".to_string());
            }

            let pending = Arc::new(AtomicI64::new(0));
            let last_activity = Arc::new(AtomicU64::new(now_ms_u64()));
            let mut net_listeners: Vec<(String, u64)> = Vec::new();
            if want_idle {
                let _ = session.ensure_domain("Network").await;
                let sid_match = session.session_id();
                for (ev, delta) in [
                    ("Network.requestWillBeSent", 1i64),
                    ("Network.loadingFinished", -1i64),
                    ("Network.loadingFailed", -1i64),
                ] {
                    let p = pending.clone();
                    let la = last_activity.clone();
                    let sm = sid_match.clone();
                    net_listeners.push(session.cdp.on(ev, move |_params, esid| {
                        if sm.is_some() && esid != sm {
                            return;
                        }
                        let next = (p.fetch_add(delta, Ordering::SeqCst) + delta).max(0);
                        p.store(next, Ordering::SeqCst);
                        la.store(now_ms_u64(), Ordering::SeqCst);
                    }));
                }
            }

            let deadline = Instant::now() + Duration::from_millis(timeout_ms);
            let result = loop {
                let mut all_ok = true;
                if let Some(t) = want_text {
                    let expr = format!(
                        "(document.body ? document.body.innerText : \"\").includes({})",
                        serde_json::to_string(t).unwrap_or_else(|_| "\"\"".to_string())
                    );
                    let ok = session
                        .send(
                            "Runtime.evaluate",
                            json!({ "expression": expr, "returnByValue": true }),
                            5000,
                        )
                        .await
                        .ok()
                        .and_then(|v| {
                            v.get("result")
                                .and_then(|r| r.get("value"))
                                .and_then(Value::as_bool)
                        })
                        .unwrap_or(false);
                    if !ok {
                        all_ok = false;
                    }
                }
                if all_ok {
                    if let Some(sel) = want_sel {
                        let expr = format!(
                            "document.querySelector({}) !== null",
                            serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".to_string())
                        );
                        let ok = session
                            .send(
                                "Runtime.evaluate",
                                json!({ "expression": expr, "returnByValue": true }),
                                5000,
                            )
                            .await
                            .ok()
                            .and_then(|v| {
                                v.get("result")
                                    .and_then(|r| r.get("value"))
                                    .and_then(Value::as_bool)
                            })
                            .unwrap_or(false);
                        if !ok {
                            all_ok = false;
                        }
                    }
                }
                if all_ok && want_load {
                    let ok = session
                        .send(
                            "Runtime.evaluate",
                            json!({ "expression": "document.readyState === 'complete'", "returnByValue": true }),
                            5000,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.get("result").and_then(|r| r.get("value")).and_then(Value::as_bool))
                        .unwrap_or(false);
                    if !ok {
                        all_ok = false;
                    }
                }
                if all_ok && want_idle {
                    let quiet = now_ms_u64().saturating_sub(last_activity.load(Ordering::SeqCst));
                    let inflight = pending.load(Ordering::SeqCst);
                    let idle_ok = (inflight == 0 && quiet >= quiet_ms)
                        || (inflight > 0 && quiet >= (quiet_ms * 4).max(5000));
                    if !idle_ok {
                        all_ok = false;
                    }
                }

                if all_ok {
                    break Ok(());
                }
                if Instant::now() >= deadline {
                    break Err(MbError::new(
                        "timeout",
                        format!("wait timed out after {timeout_s}s ({})", wanted.join(", ")),
                    ));
                }
                tokio::time::sleep(Duration::from_millis(150)).await;
            };

            for (ev, id) in net_listeners {
                session.cdp.off(&ev, id);
            }
            result?;
            Ok(json!({
                "text": format!("wait ok ({})", wanted.join(", ")),
                "waited": wanted,
            }))
        }
        "back" | "forward" => {
            let hist = session
                .send("Page.getNavigationHistory", json!({}), 10_000)
                .await?;
            let idx = hist
                .get("currentIndex")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let entries = hist
                .get("entries")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let next_idx = if command == "back" { idx - 1 } else { idx + 1 };
            if next_idx < 0 || (next_idx as usize) >= entries.len() {
                return Err(MbError::new(
                    "no_history",
                    format!("cannot go {command}: no history entry"),
                ));
            }
            let entry_id = entries[next_idx as usize]
                .get("id")
                .and_then(Value::as_i64)
                .ok_or_else(|| MbError::new("no_history", "history entry missing id"))?;
            session
                .send(
                    "Page.navigateToHistoryEntry",
                    json!({ "entryId": entry_id }),
                    15_000,
                )
                .await?;
            let _ = wait_for_load(session, 15_000).await;
            let (title, url) = page_info_synced(daemon, session).await;
            let title_disp = if title.is_empty() {
                "(untitled)"
            } else {
                &title
            };
            Ok(json!({
                "text": format!("{command} ok — {title_disp} {url}"),
                "url": url,
                "title": title,
            }))
        }
        "reload" => {
            let hard = args.get("hard").and_then(Value::as_bool).unwrap_or(false);
            session
                .send("Page.reload", json!({ "ignoreCache": hard }), 30_000)
                .await?;
            let loaded = wait_for_load(session, 30_000).await;
            let (title, url) = page_info_synced(daemon, session).await;
            let title_disp = if title.is_empty() {
                "(untitled)"
            } else {
                &title
            };
            let status = if loaded { "ok" } else { "timed out" };
            Ok(json!({
                "text": format!("reload {status} — {title_disp} {url}"),
                "url": url,
                "title": title,
                "loaded": loaded,
            }))
        }
        "dialog" => {
            let decision = args
                .get("decision")
                .and_then(Value::as_str)
                .unwrap_or("accept");
            let prompt_text = args.get("text").and_then(Value::as_str);
            let Some(info) = session.dialog() else {
                return Err(MbError::new(
                    "no_dialog",
                    "no JavaScript dialog is currently open",
                ));
            };
            let accept = decision != "dismiss";
            let mut params = json!({ "accept": accept });
            if let Some(t) = prompt_text {
                params["promptText"] = json!(t);
            }
            session
                .send("Page.handleJavaScriptDialog", params, 10_000)
                .await?;
            session.clear_dialog();
            let with_text = if prompt_text.is_some() {
                " with text"
            } else {
                ""
            };
            Ok(json!({
                "text": format!("dialog {decision}{with_text} — {}: {}", info.dialog_type, info.message),
                "type": info.dialog_type,
                "message": info.message,
                "url": info.url,
                "defaultPrompt": info.default_prompt,
            }))
        }
        "fill-secret" => {
            let ref_id = args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("fill-secret needs REF and SECRET_NAME"))?;
            let secret_name = args
                .get("secret")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("fill-secret needs REF and SECRET_NAME"))?;
            let clear = args.get("clear").and_then(Value::as_bool).unwrap_or(false);
            let explicit_totp = args.get("totp").and_then(Value::as_bool).unwrap_or(false);

            // Load secret directly from local vault (policy was already checked above).
            // Generate an RFC 6238 TOTP code when `--totp` / `totp: true` is set, OR
            // when the vault entry value is an `otpauth://totp/...` URI.
            let raw_secret = secrets::load_secret(secret_name)?;
            let is_totp = explicit_totp || secrets::is_otpauth_totp_uri(raw_secret.as_str());
            let secret = if is_totp {
                secrets::generate_totp_now(raw_secret.as_str())?
            } else {
                raw_secret
            };
            let char_len = secret.char_len();

            let entry = session.resolve_ref(ref_id).await?;
            focus_and_optionally_clear(session, entry.backend_dom_node_id, clear).await?;

            if !secret.as_str().is_empty() {
                session
                    .send(
                        "Input.insertText",
                        json!({ "text": secret.as_str() }),
                        15_000,
                    )
                    .await
                    .map_err(|e| {
                        // Never echo secret value or generated OTP code in any error path
                        MbError::new(e.code, "failed to inject secret text into element")
                    })?;
            }
            tokio::time::sleep(Duration::from_millis(80)).await;
            Ok(json!({
                "ok": true,
                "ref": ref_id,
                "secret": secret_name,
                "filled": true,
                "totp": is_totp,
                "length": char_len,
            }))
        }
        "tools" => {
            let (_, url) = page_info_synced(daemon, session).await;
            webmcp::discover_tools(session, &url).await
        }
        "call-tool" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| MbError::usage("call-tool needs a tool NAME"))?;
            let input = match args.get("input") {
                None | Some(Value::Null) => json!({}),
                Some(Value::String(s)) => {
                    let trimmed = s.trim();
                    if trimmed.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str::<Value>(trimmed).map_err(|e| {
                            MbError::usage(format!("call-tool --input is not valid JSON: {e}"))
                        })?
                    }
                }
                Some(other) => other.clone(),
            };
            webmcp::invoke_tool(session, name, &input).await
        }
        "assert" => run_assert(daemon, session, args).await,
        _ => Err(MbError::usage(format!("unknown page command: {command}"))),
    }
}

async fn focus_and_optionally_clear(
    session: &PageSession,
    backend_dom_node_id: i64,
    clear: bool,
) -> MbResult<()> {
    if session
        .send(
            "DOM.focus",
            json!({ "backendNodeId": backend_dom_node_id }),
            8000,
        )
        .await
        .is_err()
    {
        let _ = call_on_node(
            session,
            backend_dom_node_id,
            "function(){ this.focus(); }",
            vec![],
            true,
        )
        .await;
    }

    if clear {
        let is_ce = call_on_node(
            session,
            backend_dom_node_id,
            "function(){ return Boolean(this.isContentEditable); }",
            vec![],
            false,
        )
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
        if is_ce {
            let _ = call_on_node(
                session,
                backend_dom_node_id,
                "function(){ const r = document.createRange(); r.selectNodeContents(this); const s = window.getSelection(); s.removeAllRanges(); s.addRange(r); }",
                vec![],
                true,
            )
            .await;
            let _ = press_chord(session, "Backspace").await;
        } else {
            let _ = call_on_node(
                session,
                backend_dom_node_id,
                "function(){ const proto = this.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const d = Object.getOwnPropertyDescriptor(proto, 'value'); if (d && d.set) d.set.call(this, ''); else this.value = ''; this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); }",
                vec![],
                true,
            )
            .await;
        }
    }
    Ok(())
}

pub fn is_js_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

async fn run_assert(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    args: &Value,
) -> MbResult<Value> {
    let url_contains = args
        .get("urlContains")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let url_regex = args
        .get("urlRegex")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let title_contains = args
        .get("titleContains")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let text_contains = args
        .get("textContains")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let text_absent = args
        .get("textAbsent")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let role = args
        .get("role")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let name = args
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let js_expr = args
        .get("js")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if url_contains.is_none()
        && url_regex.is_none()
        && title_contains.is_none()
        && text_contains.is_none()
        && text_absent.is_none()
        && role.is_none()
        && name.is_none()
        && js_expr.is_none()
    {
        return Err(MbError::usage(
            "assert requires at least one condition (--url-contains, --url-regex, --title-contains, --text-contains, --text-absent, --role/--name, --js)",
        ));
    }

    let compiled_re = match url_regex {
        Some(pat) => Some(
            Regex::new(pat)
                .map_err(|e| MbError::usage(format!("invalid --url-regex `{pat}`: {e}")))?,
        ),
        None => None,
    };

    let (title, url) = page_info_synced(daemon, session).await;
    let mut checks: Vec<Value> = Vec::new();

    if let Some(expected) = url_contains {
        let passed = url.contains(expected);
        checks.push(json!({
            "kind": "urlContains",
            "expected": expected,
            "actual": url,
            "passed": passed,
        }));
    }

    if let (Some(pat), Some(re)) = (url_regex, compiled_re.as_ref()) {
        let passed = re.is_match(&url);
        checks.push(json!({
            "kind": "urlRegex",
            "expected": pat,
            "actual": url,
            "passed": passed,
        }));
    }

    if let Some(expected) = title_contains {
        let passed = title.contains(expected);
        checks.push(json!({
            "kind": "titleContains",
            "expected": expected,
            "actual": title,
            "passed": passed,
        }));
    }

    if text_contains.is_some() || text_absent.is_some() {
        let res = session
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": "document.body ? document.body.innerText : \"\"",
                    "returnByValue": true
                }),
                15_000,
            )
            .await?;
        let body_text = res
            .get("result")
            .and_then(|r| r.get("value"))
            .and_then(Value::as_str)
            .unwrap_or("");
        if let Some(expected) = text_contains {
            let passed = body_text.contains(expected);
            checks.push(json!({
                "kind": "textContains",
                "expected": expected,
                "passed": passed,
            }));
        }
        if let Some(expected) = text_absent {
            let passed = !body_text.contains(expected);
            checks.push(json!({
                "kind": "textAbsent",
                "expected": expected,
                "passed": passed,
            }));
        }
    }

    if role.is_some() || name.is_some() {
        let (main_nodes, frames) = session.collect_frames().await?;
        let anchor = SemanticAnchor {
            role: role.map(str::to_string),
            name: name.map(str::to_string),
            exact: false,
            nth: 0,
        };
        let matched = recipe::match_anchor_across_frames(&main_nodes, &frames, &anchor);
        let actual = matched
            .as_ref()
            .map(|m| json!({ "role": m.role, "name": m.name }))
            .unwrap_or(Value::Null);
        checks.push(json!({
            "kind": "axNode",
            "expected": { "role": role, "name": name },
            "actual": actual,
            "passed": matched.is_some(),
        }));
    }

    if let Some(expr) = js_expr {
        let res = session
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": false
                }),
                15_000,
            )
            .await?;
        if let Some(ex) = res.get("exceptionDetails") {
            let msg = ex
                .get("exception")
                .and_then(|e| e.get("description"))
                .or_else(|| ex.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("JS exception");
            checks.push(json!({
                "kind": "js",
                "expected": expr,
                "actual": format!("exception: {msg}"),
                "passed": false,
            }));
        } else {
            let val = res
                .get("result")
                .and_then(|r| r.get("value"))
                .cloned()
                .unwrap_or(Value::Null);
            let passed = is_js_truthy(&val);
            checks.push(json!({
                "kind": "js",
                "expected": expr,
                "actual": val,
                "passed": passed,
            }));
        }
    }

    let all_passed = checks
        .iter()
        .all(|c| c.get("passed") == Some(&Value::Bool(true)));

    Ok(json!({
        "ok": true,
        "passed": all_passed,
        "url": url,
        "title": title,
        "checks": checks,
    }))
}

async fn run_batch(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    owner: &str,
    args: &Value,
    pol: &Policy,
) -> MbResult<Value> {
    let steps = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| MbError::usage("batch requires a JSON array of `steps`"))?;
    let continue_on_error = args
        .get("continueOnError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delay_ms = num_arg(args, "delayMs")
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
        .unwrap_or(0);

    let total = steps.len();
    let mut completed = 0usize;
    let mut stopped_early = false;
    let mut results: Vec<Value> = Vec::with_capacity(total);
    let mut active_session = Arc::clone(session);

    for (idx, raw_step) in steps.iter().enumerate() {
        let norm = match recipe::normalize_step(raw_step) {
            Ok(n) => n,
            Err(e) => {
                let cmd_name = raw_step
                    .get("cmd")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                results.push(json!({
                    "index": idx,
                    "cmd": cmd_name,
                    "ok": false,
                    "error": { "code": e.code, "message": e.message },
                }));
                if !continue_on_error {
                    stopped_early = idx + 1 < total;
                    break;
                }
                continue;
            }
        };

        let step_res = if matches!(norm.cmd.as_str(), "tabs" | "tab" | "close") {
            match pol.check_command(&norm.cmd) {
                Ok(()) => {
                    let r = dispatch_tab_command(daemon, owner, &norm.cmd, &norm.args).await;
                    if r.is_ok() && norm.cmd == "tab" {
                        if let Some(tid) = daemon.current_tab(owner) {
                            if let Ok(new_sess) = daemon.get_or_create_page_session(&tid) {
                                active_session = new_sess;
                            }
                        }
                    }
                    r
                }
                Err(e) => Err(e),
            }
        } else {
            dispatch_single_step(daemon, &active_session, owner, &norm.cmd, &norm.args, pol).await
        };

        match step_res {
            Ok(val) => {
                if norm.cmd == "assert" && val.get("passed") == Some(&Value::Bool(false)) {
                    results.push(json!({
                        "index": idx,
                        "cmd": norm.cmd,
                        "ok": false,
                        "result": val,
                        "error": {
                            "code": "assertion_failed",
                            "message": "assert check failed",
                        },
                    }));
                    if !continue_on_error {
                        stopped_early = idx + 1 < total;
                        break;
                    }
                } else {
                    completed += 1;
                    results.push(json!({
                        "index": idx,
                        "cmd": norm.cmd,
                        "ok": true,
                        "result": val,
                    }));
                }
            }
            Err(e) => {
                results.push(json!({
                    "index": idx,
                    "cmd": norm.cmd,
                    "ok": false,
                    "error": { "code": e.code, "message": e.message },
                }));
                if !continue_on_error {
                    stopped_early = idx + 1 < total;
                    break;
                }
            }
        }

        if delay_ms > 0 && idx + 1 < total {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    let all_ok = completed == total;
    Ok(json!({
        "ok": all_ok,
        "completed": completed,
        "total": total,
        "stoppedEarly": stopped_early,
        "results": results,
    }))
}

async fn run_recipe(
    daemon: &Arc<Daemon>,
    session: &Arc<PageSession>,
    owner: &str,
    args: &Value,
    pol: &Policy,
) -> MbResult<Value> {
    let recipe_name = args
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("recipe")
        .to_string();
    let steps = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| MbError::usage("recipe-run requires a JSON array of `steps`"))?;
    let continue_on_error = args
        .get("continueOnError")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let delay_ms = num_arg(args, "delayMs")
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as u64)
        .unwrap_or(0);

    let total = steps.len();
    let mut completed = 0usize;
    let mut stopped_early = false;
    let mut needs_reexplore = false;
    let mut failed_step: Option<usize> = None;
    let mut first_error: Option<Value> = None;
    let mut results: Vec<Value> = Vec::with_capacity(total);
    let mut active_session = Arc::clone(session);

    for (idx, raw_step) in steps.iter().enumerate() {
        let mut norm = match recipe::normalize_step(raw_step) {
            Ok(n) => n,
            Err(e) => {
                let err_obj = json!({ "code": e.code, "message": e.message });
                if first_error.is_none() {
                    first_error = Some(err_obj.clone());
                    failed_step = Some(idx);
                }
                results.push(json!({
                    "index": idx,
                    "cmd": raw_step.get("cmd").and_then(Value::as_str).unwrap_or(""),
                    "ok": false,
                    "resolution": "direct",
                    "error": err_obj,
                }));
                if !continue_on_error {
                    stopped_early = idx + 1 < total;
                    break;
                }
                continue;
            }
        };

        let mut resolution = "direct";
        let mut resolved_ref: Option<String> = None;

        // Self-healing semantic element resolution
        if recipe::step_uses_element_ref(&norm.cmd) {
            let saved_ref = norm
                .args
                .get("ref")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);

            if let Some(ref rid) = saved_ref {
                match active_session.resolve_ref_cached_only(rid).await {
                    Ok(_) => {
                        resolution = "cacheHit";
                    }
                    Err(stale_err) => {
                        if let Some(ref anchor) = norm.anchor {
                            match heal_step_anchor(&active_session, anchor, Some(rid.as_str()))
                                .await
                            {
                                Ok(healed_ref) => {
                                    if let Some(obj) = norm.args.as_object_mut() {
                                        obj.insert("ref".into(), json!(healed_ref));
                                    }
                                    resolved_ref = Some(healed_ref);
                                    resolution = "healed";
                                }
                                Err(heal_err) => {
                                    needs_reexplore = true;
                                    let err_obj = json!({
                                        "code": heal_err.code,
                                        "message": heal_err.message,
                                        "anchor": anchor,
                                    });
                                    if first_error.is_none() {
                                        first_error = Some(err_obj.clone());
                                        failed_step = Some(idx);
                                    }
                                    results.push(json!({
                                        "index": idx,
                                        "cmd": norm.cmd,
                                        "ok": false,
                                        "resolution": "failed",
                                        "needsReexplore": true,
                                        "error": err_obj,
                                    }));
                                    if !continue_on_error {
                                        stopped_early = idx + 1 < total;
                                        break;
                                    }
                                    continue;
                                }
                            }
                        } else {
                            // No anchor; try standard ref re-resolution
                            match active_session.resolve_ref(rid).await {
                                Ok(_) => {
                                    resolution = "healed";
                                }
                                Err(_) => {
                                    needs_reexplore = true;
                                    let err_obj = json!({
                                        "code": stale_err.code,
                                        "message": stale_err.message,
                                    });
                                    if first_error.is_none() {
                                        first_error = Some(err_obj.clone());
                                        failed_step = Some(idx);
                                    }
                                    results.push(json!({
                                        "index": idx,
                                        "cmd": norm.cmd,
                                        "ok": false,
                                        "resolution": "failed",
                                        "needsReexplore": true,
                                        "error": err_obj,
                                    }));
                                    if !continue_on_error {
                                        stopped_early = idx + 1 < total;
                                        break;
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
            } else if let Some(ref anchor) = norm.anchor {
                match heal_step_anchor(&active_session, anchor, None).await {
                    Ok(healed_ref) => {
                        if let Some(obj) = norm.args.as_object_mut() {
                            obj.insert("ref".into(), json!(healed_ref));
                        }
                        resolved_ref = Some(healed_ref);
                        resolution = "healed";
                    }
                    Err(heal_err) => {
                        needs_reexplore = true;
                        let err_obj = json!({
                            "code": heal_err.code,
                            "message": heal_err.message,
                            "anchor": anchor,
                        });
                        if first_error.is_none() {
                            first_error = Some(err_obj.clone());
                            failed_step = Some(idx);
                        }
                        results.push(json!({
                            "index": idx,
                            "cmd": norm.cmd,
                            "ok": false,
                            "resolution": "failed",
                            "needsReexplore": true,
                            "error": err_obj,
                        }));
                        if !continue_on_error {
                            stopped_early = idx + 1 < total;
                            break;
                        }
                        continue;
                    }
                }
            }
        }

        let step_res = if matches!(norm.cmd.as_str(), "tabs" | "tab" | "close") {
            match pol.check_command(&norm.cmd) {
                Ok(()) => {
                    let r = dispatch_tab_command(daemon, owner, &norm.cmd, &norm.args).await;
                    if r.is_ok() && norm.cmd == "tab" {
                        if let Some(tid) = daemon.current_tab(owner) {
                            if let Ok(new_sess) = daemon.get_or_create_page_session(&tid) {
                                active_session = new_sess;
                            }
                        }
                    }
                    r
                }
                Err(e) => Err(e),
            }
        } else {
            dispatch_single_step(daemon, &active_session, owner, &norm.cmd, &norm.args, pol).await
        };

        match step_res {
            Ok(val) => {
                if norm.cmd == "assert" && val.get("passed") == Some(&Value::Bool(false)) {
                    let err_obj = json!({
                        "code": "assertion_failed",
                        "message": "assert check failed",
                    });
                    if first_error.is_none() {
                        first_error = Some(err_obj.clone());
                        failed_step = Some(idx);
                    }
                    results.push(json!({
                        "index": idx,
                        "cmd": norm.cmd,
                        "ok": false,
                        "resolution": resolution,
                        "result": val,
                        "error": err_obj,
                    }));
                    if !continue_on_error {
                        stopped_early = idx + 1 < total;
                        break;
                    }
                } else {
                    completed += 1;
                    let mut entry = Map::new();
                    entry.insert("index".into(), json!(idx));
                    entry.insert("cmd".into(), json!(norm.cmd));
                    entry.insert("ok".into(), json!(true));
                    entry.insert("resolution".into(), json!(resolution));
                    if let Some(rr) = resolved_ref {
                        entry.insert("resolvedRef".into(), json!(rr));
                    }
                    entry.insert("result".into(), val);
                    results.push(Value::Object(entry));
                }
            }
            Err(e) => {
                if e.code == "stale_ref" || e.code == "not_visible" {
                    needs_reexplore = true;
                }
                let err_obj = json!({ "code": e.code, "message": e.message });
                if first_error.is_none() {
                    first_error = Some(err_obj.clone());
                    failed_step = Some(idx);
                }
                results.push(json!({
                    "index": idx,
                    "cmd": norm.cmd,
                    "ok": false,
                    "resolution": resolution,
                    "error": err_obj,
                }));
                if !continue_on_error {
                    stopped_early = idx + 1 < total;
                    break;
                }
            }
        }

        if delay_ms > 0 && idx + 1 < total {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
    }

    let all_ok = completed == total;
    let mut out = Map::new();
    out.insert("ok".into(), json!(all_ok));
    out.insert("recipe".into(), json!(recipe_name));
    out.insert("completed".into(), json!(completed));
    out.insert("total".into(), json!(total));
    out.insert("stoppedEarly".into(), json!(stopped_early));
    out.insert("needsReexplore".into(), json!(needs_reexplore));
    if let Some(fs_idx) = failed_step {
        out.insert("failedStep".into(), json!(fs_idx));
    }
    if let Some(err_obj) = first_error {
        out.insert("error".into(), err_obj);
    }
    out.insert("results".into(), Value::Array(results));
    Ok(Value::Object(out))
}

async fn heal_step_anchor(
    session: &PageSession,
    anchor: &SemanticAnchor,
    preferred_ref: Option<&str>,
) -> MbResult<String> {
    let (main_nodes, frames) = session.collect_frames().await?;
    let Some(matched) = recipe::match_anchor_across_frames(&main_nodes, &frames, anchor) else {
        return Err(MbError::new(
            "anchor_not_found",
            format!(
                "no element matched semantic anchor (role={:?}, name={:?})",
                anchor.role, anchor.name
            ),
        ));
    };
    let ref_id = session.register_healed_ref(
        preferred_ref,
        RefEntry {
            backend_dom_node_id: matched.backend_dom_node_id,
            frame_id: matched.frame_id,
            role: matched.role,
            name: matched.name,
            nth: anchor.nth,
        },
    );
    Ok(ref_id)
}

fn now_ms_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
