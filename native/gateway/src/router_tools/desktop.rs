//! Low-token, high-speed MultiCC Agent (`agent.sock`) execution bridge for
//! Router MCP (`desktop_inspect`, `desktop_snap`, `desktop_act`).
//!
//! Supports both:
//! - Build 15+ native MultiCC Agent capabilities (`activate`, `wait-stable`,
//!   multi-action live snapshot reuse, in-agent logical/JPEG capture), and
//! - Seamless fallback orchestration against older installed MultiCC Agent
//!   builds (auto-refreshing single-use snapshots, Rust-side adaptive UI settle
//!   fingerprinting, and post-capture `sips` logical/JPEG conversion).

#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(unix)]
use std::time::{Duration, Instant};

use axum::http::StatusCode;
#[cfg(unix)]
use multicc_core::desktop_fast::{format_compact_see, ui_fingerprint};
#[cfg(unix)]
use serde_json::json;
use serde_json::Value;

use super::{Error, Turn};
use crate::app::App;

#[cfg(unix)]
fn agent_socket_path(app: &App) -> PathBuf {
    std::env::var_os("MULTICC_AGENT_SOCK")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.home_dir.join(".multicc/agent/agent.sock"))
}

#[cfg(unix)]
async fn connect_agent(sock: &Path) -> Result<tokio::net::UnixStream, Error> {
    tokio::net::UnixStream::connect(sock).await.map_err(|err| {
        Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "desktop_agent_unavailable",
            format!(
                "MultiCC Agent is not reachable at {}: {err}. Do not fall back to screencapture/osascript.",
                sock.display()
            ),
        )
    })
}

#[cfg(unix)]
async fn agent_rpc_on_stream(
    mut stream: tokio::net::UnixStream,
    req: &Value,
) -> Result<Value, Error> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let line = format!("{req}\n");
    stream.write_all(line.as_bytes()).await.map_err(|err| {
        Error::new(
            StatusCode::BAD_GATEWAY,
            "desktop_agent_io",
            format!("failed to write to MultiCC Agent: {err}"),
        )
    })?;
    let _ = stream.flush().await;
    let mut reader = BufReader::new(stream);
    let mut reply = String::new();
    reader.read_line(&mut reply).await.map_err(|err| {
        Error::new(
            StatusCode::BAD_GATEWAY,
            "desktop_agent_io",
            format!("failed to read MultiCC Agent reply: {err}"),
        )
    })?;
    serde_json::from_str(reply.trim()).map_err(|err| {
        Error::new(
            StatusCode::BAD_GATEWAY,
            "desktop_agent_invalid_reply",
            format!("invalid JSON from MultiCC Agent: {err}"),
        )
    })
}

#[cfg(unix)]
async fn agent_rpc(sock: &Path, req: &Value) -> Result<Value, Error> {
    let stream = connect_agent(sock).await?;
    agent_rpc_on_stream(stream, req).await
}

pub async fn inspect(app: &App, turn: &Arc<Turn>, mut payload: Value) -> Result<Value, Error> {
    #[cfg(not(unix))]
    {
        let _ = (app, turn, &mut payload);
        Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "desktop_agent_unsupported",
            "router-mcp desktop tools currently require a Unix MultiCC Agent socket",
        ))
    }
    #[cfg(unix)]
    {
        let sock = agent_socket_path(app);
        let is_see = payload.get("op").and_then(Value::as_str) == Some("see");
        let compact = payload
            .as_object_mut()
            .and_then(|o| o.remove("_compact"))
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let limit = payload
            .as_object_mut()
            .and_then(|o| if is_see { o.remove("limit") } else { None })
            .and_then(|v| v.as_u64())
            .unwrap_or(80) as usize;

        payload["session"] = json!(turn.session_id);
        let mut parsed = tokio::time::timeout(Duration::from_secs(18), agent_rpc(&sock, &payload))
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "desktop_agent_timeout",
                    "MultiCC Agent did not respond within 18s",
                )
            })??;

        if parsed.get("ok") == Some(&Value::Bool(false))
            && parsed
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|e| e.contains("unknown op"))
        {
            parsed["hint"] = json!(
                "Running MultiCC Agent predates displays/windows op; rebuild or restart MultiCC Agent to enable it."
            );
        }
        if is_see && compact && parsed.get("ok") == Some(&Value::Bool(true)) {
            return Ok(format_compact_see(&parsed, limit));
        }
        Ok(parsed)
    }
}

#[cfg(unix)]
fn prepare_session_capture_dir(app: &App, session_id: &str) -> Result<PathBuf, Error> {
    let raw_sid: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe_sid = if raw_sid.is_empty() || raw_sid == "." || raw_sid == ".." {
        "session".to_string()
    } else {
        raw_sid
    };
    let assist_root = app.home_dir.join(".multicc/assist");
    if let Ok(meta) = std::fs::symlink_metadata(&assist_root) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "desktop_capture_dir_symlink",
                "refusing to write capture under symlinked assist directory",
            ));
        }
    }
    let dir = assist_root.join(&safe_sid);
    if let Ok(meta) = std::fs::symlink_metadata(&dir) {
        if meta.file_type().is_symlink() {
            return Err(Error::new(
                StatusCode::FORBIDDEN,
                "desktop_capture_dir_symlink",
                "refusing to write capture under symlinked session directory",
            ));
        }
    }
    std::fs::create_dir_all(&dir).map_err(|err| {
        Error::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "desktop_capture_dir_failed",
            format!("failed to prepare session capture directory: {err}"),
        )
    })?;
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(dir)
}

#[cfg(unix)]
async fn read_image_dimensions_sips(path: &Path) -> Option<(u32, u32)> {
    if !Path::new("/usr/bin/sips").is_file() {
        return None;
    }
    let out = tokio::process::Command::new("/usr/bin/sips")
        .args(["-g", "pixelWidth", "-g", "pixelHeight"])
        .arg(path)
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut pw = None;
    let mut ph = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("pixelWidth:") {
            pw = rest.trim().parse::<u32>().ok();
        } else if let Some(rest) = trimmed.strip_prefix("pixelHeight:") {
            ph = rest.trim().parse::<u32>().ok();
        }
    }
    match (pw, ph) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
        _ => None,
    }
}

#[cfg(unix)]
async fn sips_convert_or_resize(
    src: &Path,
    dst: &Path,
    target_dims: Option<(u32, u32)>,
    jpeg_quality: Option<u64>,
) -> Result<(), Error> {
    let mut cmd = tokio::process::Command::new("/usr/bin/sips");
    if let Some(q) = jpeg_quality {
        cmd.args([
            "-s",
            "format",
            "jpeg",
            "-s",
            "formatOptions",
            &q.to_string(),
        ]);
    }
    if let Some((tw, th)) = target_dims {
        cmd.args(["-z", &th.to_string(), &tw.to_string()]);
    }
    cmd.arg(src).arg("--out").arg(dst);
    let out = cmd.output().await.map_err(|err| {
        Error::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "desktop_capture_transform_failed",
            format!("failed to invoke image scaler: {err}"),
        )
    })?;
    if !out.status.success() {
        return Err(Error::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "desktop_capture_transform_failed",
            format!(
                "image transform failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub async fn snap(app: &App, turn: &Arc<Turn>, mut payload: Value) -> Result<Value, Error> {
    #[cfg(not(unix))]
    {
        let _ = (app, turn, &mut payload);
        Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "desktop_agent_unsupported",
            "router-mcp desktop tools currently require a Unix MultiCC Agent socket",
        ))
    }
    #[cfg(unix)]
    {
        let sock = agent_socket_path(app);
        let requested_display_index = payload.get("displayIndex").is_some();
        let requested_filename = payload
            .as_object_mut()
            .and_then(|obj| obj.remove("filename"))
            .and_then(|v| v.as_str().map(str::to_owned));
        let window_app = payload
            .as_object_mut()
            .and_then(|obj| obj.remove("app"))
            .and_then(|v| v.as_str().map(str::to_owned));
        let format = payload
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("png")
            .to_owned();
        let quality = payload.get("quality").and_then(Value::as_u64).unwrap_or(78);
        let scale = payload
            .get("scale")
            .and_then(Value::as_str)
            .unwrap_or("logical")
            .to_owned();

        let io_fut = async {
            // Connect to MultiCC Agent FIRST so an offline Agent causes zero
            // local directory or filesystem side effects, without dropping an
            // empty probe socket (which would otherwise write an error on EOF).
            let preconnected = if window_app.is_none() {
                Some(connect_agent(&sock).await?)
            } else {
                None
            };

            let mut auto_window_meta: Option<Value> = None;
            if let Some(ref target_app) = window_app {
                let normalized = multicc_core::desktop_fast::normalize_app_alias(target_app);
                let mut wins_reply = agent_rpc(
                    &sock,
                    &json!({
                        "op": "windows",
                        "app": normalized,
                        "onScreenOnly": true,
                        "limit": 20,
                        "session": turn.session_id,
                    }),
                )
                .await?;
                if wins_reply
                    .get("windows")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty)
                    && normalized != *target_app
                {
                    wins_reply = agent_rpc(
                        &sock,
                        &json!({
                            "op": "windows",
                            "app": target_app,
                            "onScreenOnly": true,
                            "limit": 20,
                            "session": turn.session_id,
                        }),
                    )
                    .await?;
                }
                let win = wins_reply
                    .get("windows")
                    .and_then(Value::as_array)
                    .and_then(|arr| {
                        arr.iter().find(|w| {
                            w.get("bounds").and_then(Value::as_array).is_some_and(|b| {
                                b.len() == 4
                                    && b[2].as_i64().unwrap_or(0) > 0
                                    && b[3].as_i64().unwrap_or(0) > 0
                            })
                        })
                    })
                    .cloned()
                    .ok_or_else(|| {
                        Error::new(
                            StatusCode::NOT_FOUND,
                            "desktop_window_not_found",
                            format!("no on-screen window found for app '{target_app}'"),
                        )
                    })?;
                let b = win["bounds"].as_array().unwrap();
                let wx = b[0].as_i64().unwrap_or(0);
                let wy = b[1].as_i64().unwrap_or(0);
                let ww = b[2].as_i64().unwrap_or(1);
                let wh = b[3].as_i64().unwrap_or(1);

                let mut disp_ox = 0i64;
                let mut disp_oy = 0i64;
                let mut disp_w = 16384i64;
                let mut disp_h = 16384i64;
                let disp_reply = agent_rpc(
                    &sock,
                    &json!({"op": "displays", "session": turn.session_id}),
                )
                .await
                .unwrap_or_else(|_| json!({}));
                if let Some(displays) = disp_reply.get("displays").and_then(Value::as_array) {
                    let cx = wx + ww / 2;
                    let cy = wy + wh / 2;
                    let chosen = displays
                        .iter()
                        .find(|d| {
                            let dx = d.get("x").and_then(Value::as_i64).unwrap_or(0);
                            let dy = d.get("y").and_then(Value::as_i64).unwrap_or(0);
                            let dw = d.get("width").and_then(Value::as_i64).unwrap_or(0);
                            let dh = d.get("height").and_then(Value::as_i64).unwrap_or(0);
                            cx >= dx && cx < dx + dw && cy >= dy && cy < dy + dh
                        })
                        .or_else(|| {
                            displays
                                .iter()
                                .find(|d| d.get("main") == Some(&Value::Bool(true)))
                        })
                        .or_else(|| displays.first());
                    if let Some(d) = chosen {
                        disp_ox = d.get("x").and_then(Value::as_i64).unwrap_or(0);
                        disp_oy = d.get("y").and_then(Value::as_i64).unwrap_or(0);
                        disp_w = d.get("width").and_then(Value::as_i64).unwrap_or(16384);
                        disp_h = d.get("height").and_then(Value::as_i64).unwrap_or(16384);
                        if payload.get("displayId").is_none()
                            && payload.get("displayIndex").is_none()
                        {
                            if let Some(did) = d.get("displayId").and_then(Value::as_u64) {
                                payload["displayId"] = json!(did);
                            }
                        }
                    }
                }
                let rx = (wx - disp_ox).max(0);
                let ry = (wy - disp_oy).max(0);
                let rw = (wx - disp_ox + ww).min(disp_w) - rx;
                let rh = (wy - disp_oy + wh).min(disp_h) - ry;
                if rw <= 0 || rh <= 0 {
                    return Err(Error::new(
                        StatusCode::CONFLICT,
                        "desktop_window_offscreen",
                        format!("window for '{target_app}' does not intersect an online display"),
                    ));
                }
                payload["rect"] = json!([rx, ry, rw, rh]);
                auto_window_meta = Some(json!({
                    "windowId": win.get("windowId"),
                    "app": win.get("app"),
                    "title": win.get("title"),
                    "globalBounds": [wx, wy, ww, wh],
                }));
            }

            let dir = prepare_session_capture_dir(app, &turn.session_id)?;
            let nonce = multicc_core::random_id::random_uuid_v4()
                .map(|u| u.chars().take(8).collect::<String>())
                .unwrap_or_else(|_| std::process::id().to_string());
            let ext = if format == "jpeg" { "jpg" } else { "png" };
            let file_name = match requested_filename {
                Some(name) => name,
                None => {
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    format!("snap_{ts}_{nonce}.{ext}")
                }
            };
            let out_path = dir.join(file_name);
            if out_path.exists() {
                return Err(Error::new(
                    StatusCode::CONFLICT,
                    "desktop_capture_exists",
                    format!(
                        "capture destination already exists ({}); omit filename or choose a fresh name",
                        out_path.display()
                    ),
                ));
            }

            payload["path"] = json!(out_path.to_string_lossy());
            payload["exclusive"] = json!(true);
            payload["session"] = json!(turn.session_id);
            payload["scale"] = json!(scale);
            payload["format"] = json!(format);
            if format == "jpeg" {
                payload["quality"] = json!((quality as f64) / 100.0);
            }

            let mut parsed = if let Some(stream) = preconnected {
                agent_rpc_on_stream(stream, &payload).await?
            } else {
                agent_rpc(&sock, &payload).await?
            };

            // Backward-compatibility shim for Build 14 Agent (which requires `.png`
            // suffix and always writes native 2x Retina pixels).
            let rejected_non_png = parsed.get("ok") == Some(&Value::Bool(false))
                && format == "jpeg"
                && parsed
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.contains(".png"));

            if rejected_non_png {
                let tmp_png = dir.join(format!("snap_tmp_{nonce}.png"));
                let mut fallback_req = payload.clone();
                fallback_req["path"] = json!(tmp_png.to_string_lossy());
                parsed = agent_rpc(&sock, &fallback_req).await?;
                if parsed.get("ok") == Some(&Value::Bool(true)) {
                    let target_dims = if scale == "logical" {
                        target_logical_dims(&parsed)
                    } else {
                        None
                    };
                    let conv_res =
                        sips_convert_or_resize(&tmp_png, &out_path, target_dims, Some(quality))
                            .await;
                    let _ = std::fs::remove_file(&tmp_png);
                    conv_res?;
                    parsed["path"] = json!(out_path.to_string_lossy());
                    parsed["format"] = json!("jpeg");
                    if let Some((tw, th)) = target_dims {
                        parsed["pixelWidth"] = json!(tw);
                        parsed["pixelHeight"] = json!(th);
                        parsed["scaled"] = json!(true);
                    }
                } else {
                    let _ = std::fs::remove_file(&tmp_png);
                }
            } else if parsed.get("ok") == Some(&Value::Bool(true))
                && scale == "logical"
                && parsed.get("scaled") != Some(&Value::Bool(true))
            {
                if let Some((tw, th)) = target_logical_dims(&parsed) {
                    if let Some((pw, ph)) = read_image_dimensions_sips(&out_path).await {
                        if pw > tw || ph > th {
                            let jpeg_q = (format == "jpeg").then_some(quality);
                            sips_convert_or_resize(&out_path, &out_path, Some((tw, th)), jpeg_q)
                                .await?;
                        }
                        parsed["pixelWidth"] = json!(tw);
                        parsed["pixelHeight"] = json!(th);
                        parsed["scaled"] = json!(true);
                    }
                }
            }

            if requested_display_index
                && parsed.get("ok") == Some(&Value::Bool(true))
                && parsed.get("displayId").is_none()
            {
                return Err(Error::new(
                    StatusCode::CONFLICT,
                    "desktop_agent_outdated",
                    "Running MultiCC Agent did not confirm displayIndex selection (predates multi-display snap); rebuild/restart MultiCC Agent before targeting secondary displays.",
                ));
            }
            if parsed.get("ok") == Some(&Value::Bool(true)) {
                if parsed.get("path").is_none() {
                    parsed["path"] = json!(out_path.to_string_lossy());
                }
                parsed["format"] = json!(format);
                parsed["scale"] = json!(scale);
                if scale == "logical" {
                    parsed["coordinateScaleX"] = json!(1.0);
                    parsed["coordinateScaleY"] = json!(1.0);
                }
                if let Some(win_meta) = auto_window_meta {
                    parsed["window"] = win_meta;
                }
            }
            Ok(parsed)
        };

        tokio::time::timeout(Duration::from_secs(18), io_fut)
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "desktop_agent_timeout",
                    "MultiCC Agent did not respond within 18s",
                )
            })?
    }
}

#[cfg(unix)]
fn target_logical_dims(parsed: &Value) -> Option<(u32, u32)> {
    let tw = parsed
        .get("cropWidth")
        .or_else(|| parsed.get("width"))
        .or_else(|| parsed.get("logicalWidth"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    let th = parsed
        .get("cropHeight")
        .or_else(|| parsed.get("height"))
        .or_else(|| parsed.get("logicalHeight"))
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())?;
    (tw > 0 && th > 0).then_some((tw, th))
}

#[cfg(unix)]
async fn resolve_default_scroll_point(
    sock: &Path,
    session_id: &str,
    target_app: Option<&str>,
) -> (f64, f64) {
    let mut win_req = json!({
        "op": "windows",
        "onScreenOnly": true,
        "limit": 10,
        "session": session_id,
    });
    if let Some(app_name) = target_app.filter(|s| !s.is_empty()) {
        win_req["app"] = json!(multicc_core::desktop_fast::normalize_app_alias(app_name));
    }
    if let Ok(wins) = agent_rpc(sock, &win_req).await {
        if let Some(b) = wins
            .get("windows")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|w| w.get("bounds"))
            .and_then(Value::as_array)
            .filter(|b| b.len() == 4)
        {
            let x = b[0].as_f64().unwrap_or(0.0);
            let y = b[1].as_f64().unwrap_or(0.0);
            let w = b[2].as_f64().unwrap_or(0.0);
            let h = b[3].as_f64().unwrap_or(0.0);
            if w > 40.0 && h > 40.0 {
                return ((x + w * 0.5).round(), (y + h * 0.5).round());
            }
        }
    }
    if let Ok(disps) = agent_rpc(sock, &json!({"op": "displays", "session": session_id})).await {
        if let Some(d) = disps
            .get("displays")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .find(|d| d.get("main") == Some(&Value::Bool(true)))
                    .or_else(|| arr.first())
            })
        {
            let x = d.get("x").and_then(Value::as_f64).unwrap_or(0.0);
            let y = d.get("y").and_then(Value::as_f64).unwrap_or(0.0);
            let w = d.get("width").and_then(Value::as_f64).unwrap_or(1440.0);
            let h = d.get("height").and_then(Value::as_f64).unwrap_or(900.0);
            return ((x + w * 0.5).round(), (y + h * 0.5).round());
        }
    }
    (640.0, 420.0)
}

#[cfg(unix)]
async fn wait_stable_fallback(
    sock: &Path,
    session_id: &str,
    target_app: Option<&str>,
    timeout_ms: u64,
    settle_ms: u64,
) -> Value {
    let start = Instant::now();
    let deadline = start + Duration::from_millis(timeout_ms.clamp(50, 10_000));
    let quiet_needed = Duration::from_millis(settle_ms.clamp(40, 2_000));
    let change_window = Duration::from_millis((timeout_ms / 2).clamp(120, 600));
    let poll_interval = Duration::from_millis(50);

    let probe = |app_opt: Option<&str>| {
        let mut req = json!({"op": "see", "session": session_id});
        if let Some(a) = app_opt.filter(|s| !s.is_empty()) {
            req["app"] = json!(multicc_core::desktop_fast::normalize_app_alias(a));
        }
        req
    };

    let initial_res = agent_rpc(sock, &probe(target_app))
        .await
        .unwrap_or_else(|_| json!({}));
    let initial_fp = ui_fingerprint(&initial_res);
    let mut last_fp = initial_fp.clone();
    let mut last_change_at = Instant::now();
    let mut saw_change = false;
    let mut settled = false;

    while Instant::now() < deadline {
        tokio::time::sleep(poll_interval).await;
        let cur_res = agent_rpc(sock, &probe(target_app))
            .await
            .unwrap_or_else(|_| json!({}));
        let cur_fp = ui_fingerprint(&cur_res);
        if cur_fp != last_fp {
            if cur_fp != initial_fp {
                saw_change = true;
            }
            last_fp = cur_fp;
            last_change_at = Instant::now();
            continue;
        }
        let since_change = Instant::now().saturating_duration_since(last_change_at);
        let since_start = Instant::now().saturating_duration_since(start);
        if (saw_change && since_change >= quiet_needed)
            || (!saw_change && since_start >= change_window.max(quiet_needed))
        {
            settled = true;
            break;
        }
    }

    json!({
        "ok": true,
        "op": "wait-stable",
        "changed": saw_change,
        "settled": settled,
        "elapsedMs": start.elapsed().as_millis() as u64,
    })
}

#[cfg(unix)]
fn step_is_mutation(op: &str) -> bool {
    matches!(
        op,
        "activate"
            | "click"
            | "click-el"
            | "dclick-el"
            | "rclick-el"
            | "click-text"
            | "move"
            | "scroll"
            | "drag"
            | "type"
            | "type-el"
            | "press"
            | "set"
            | "type-secret"
            | "set-secret"
    )
}

pub async fn act(app: &App, turn: &Arc<Turn>, spec: Value) -> Result<Value, Error> {
    #[cfg(not(unix))]
    {
        let _ = (app, turn, spec);
        Err(Error::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "desktop_agent_unsupported",
            "router-mcp desktop tools currently require a Unix MultiCC Agent socket",
        ))
    }
    #[cfg(unix)]
    {
        let sock = agent_socket_path(app);
        let mut steps = spec
            .get("steps")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut active_app = spec.get("app").and_then(Value::as_str).map(str::to_owned);
        let settle_ms = spec.get("settleMs").and_then(Value::as_u64).unwrap_or(120);
        let settle_timeout_ms = spec
            .get("settleTimeoutMs")
            .and_then(Value::as_u64)
            .unwrap_or(1200);
        let observe_after = spec
            .get("observeAfter")
            .and_then(Value::as_str)
            .unwrap_or("see");
        let observe_limit = spec
            .get("observeLimit")
            .and_then(Value::as_u64)
            .unwrap_or(60) as usize;
        let stop_on_error = spec
            .get("stopOnError")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let yield_on_mouse_move = spec
            .get("yieldOnMouseMove")
            .and_then(Value::as_bool)
            .unwrap_or(true);

        let io_fut = async {
            let status =
                agent_rpc(&sock, &json!({"op": "status", "session": turn.session_id})).await?;
            let features = status.get("features").cloned().unwrap_or_else(|| json!({}));
            let native_fast_batch = features.get("activate") == Some(&Value::Bool(true))
                && features.get("waitStable") == Some(&Value::Bool(true))
                && features.get("multiActionSnapshot") == Some(&Value::Bool(true));

            let mut default_pt: Option<(f64, f64)> = None;
            let mut has_mutation = false;
            for step in &mut steps {
                let op = step.get("op").and_then(Value::as_str).unwrap_or("");
                if step_is_mutation(op) {
                    has_mutation = true;
                }
                if op == "activate" {
                    if let Some(a) = step.get("app").and_then(Value::as_str) {
                        active_app = Some(a.to_string());
                        default_pt = None;
                    }
                }
                if op == "scroll" && step.get("autoPoint") == Some(&Value::Bool(true)) {
                    let (cx, cy) = match default_pt {
                        Some(pt) => pt,
                        None => {
                            let pt = resolve_default_scroll_point(
                                &sock,
                                &turn.session_id,
                                active_app.as_deref(),
                            )
                            .await;
                            default_pt = Some(pt);
                            pt
                        }
                    };
                    if let Some(obj) = step.as_object_mut() {
                        obj.remove("autoPoint");
                        obj.insert("x".to_string(), json!(cx));
                        obj.insert("y".to_string(), json!(cy));
                    }
                }
            }

            let mut reply = if native_fast_batch {
                let mut batch_steps = Vec::with_capacity(steps.len() + 2);
                let mut saw_see = false;
                for mut s in steps {
                    let op = s.get("op").and_then(Value::as_str).unwrap_or("");
                    if op == "see" {
                        saw_see = true;
                    } else if op == "activate" {
                        saw_see = false;
                    } else if s.get("liveFallback") == Some(&Value::Bool(true)) && !saw_see {
                        let mut see_step = json!({"op": "see"});
                        if let Some(ref a) = active_app {
                            see_step["app"] = json!(a);
                        }
                        batch_steps.push(see_step);
                        saw_see = true;
                    }
                    if let Some(obj) = s.as_object_mut() {
                        obj.remove("liveFallback");
                    }
                    batch_steps.push(s);
                }
                let ends_with_wait = batch_steps.last().is_some_and(|last| {
                    matches!(
                        last.get("op").and_then(Value::as_str),
                        Some("wait" | "wait-stable" | "verify")
                    )
                });
                if has_mutation && settle_ms > 0 && !ends_with_wait {
                    batch_steps.push(json!({
                        "op": "wait-stable",
                        "timeoutMs": settle_timeout_ms,
                        "settleMs": settle_ms,
                    }));
                }
                agent_rpc(
                    &sock,
                    &json!({
                        "op": "batch",
                        "session": turn.session_id,
                        "steps": batch_steps,
                        "stopOnError": stop_on_error,
                        "yieldOnMouseMove": yield_on_mouse_move,
                    }),
                )
                .await?
            } else {
                execute_compat_sequence(
                    &sock,
                    &turn.session_id,
                    steps,
                    active_app.clone(),
                    settle_ms,
                    settle_timeout_ms,
                    has_mutation,
                    stop_on_error,
                    yield_on_mouse_move,
                )
                .await?
            };

            let stopped_reason = reply
                .get("stoppedReason")
                .or_else(|| reply.get("reason"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let halted_by_human = matches!(
                stopped_reason.as_deref(),
                Some("user-stopped" | "user-takeover" | "busy" | "screen-locked")
            );

            if observe_after != "none" && !halted_by_human {
                match observe_after {
                    "see" => {
                        let mut see_req = json!({
                            "op": "see",
                            "session": turn.session_id,
                        });
                        if let Some(ref a) = active_app {
                            see_req["app"] = json!(a);
                        }
                        if let Ok(see_res) = agent_rpc(&sock, &see_req).await {
                            reply["observation"] = format_compact_see(&see_res, observe_limit);
                        }
                    }
                    "windows" => {
                        let mut win_req = json!({
                            "op": "windows",
                            "onScreenOnly": true,
                            "limit": observe_limit,
                            "session": turn.session_id,
                        });
                        if let Some(ref a) = active_app {
                            win_req["app"] = json!(a);
                        }
                        if let Ok(win_res) = agent_rpc(&sock, &win_req).await {
                            reply["observation"] = win_res;
                        }
                    }
                    _ => {}
                }
            }
            Ok(reply)
        };

        tokio::time::timeout(Duration::from_secs(45), io_fut)
            .await
            .map_err(|_| {
                Error::new(
                    StatusCode::GATEWAY_TIMEOUT,
                    "desktop_agent_timeout",
                    "MultiCC Agent batch execution did not complete within 45s",
                )
            })?
    }
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn execute_compat_sequence(
    sock: &Path,
    session_id: &str,
    steps: Vec<Value>,
    mut active_app: Option<String>,
    settle_ms: u64,
    settle_timeout_ms: u64,
    has_mutation: bool,
    stop_on_error: bool,
    yield_on_mouse_move: bool,
) -> Result<Value, Error> {
    let _ = agent_rpc(
        sock,
        &json!({"op": "lease", "seconds": 120, "session": session_id}),
    )
    .await;

    let total = steps.len();
    let mut results = Vec::with_capacity(total + 1);
    let mut completed = 0usize;
    let mut stopped_reason: Option<String> = None;
    let mut ended_with_wait = false;

    for mut step in steps {
        let op = step
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        ended_with_wait = matches!(op.as_str(), "wait" | "wait-stable");

        if op == "wait" {
            let ms = step
                .get("ms")
                .and_then(Value::as_u64)
                .unwrap_or(100)
                .min(30_000);
            tokio::time::sleep(Duration::from_millis(ms)).await;
            results.push(json!({"ok": true, "op": "wait", "ms": ms}));
            completed += 1;
            continue;
        }

        if op == "wait-stable" {
            let t_ms = step
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(settle_timeout_ms);
            let s_ms = step
                .get("settleMs")
                .and_then(Value::as_u64)
                .unwrap_or(settle_ms);
            let res =
                wait_stable_fallback(sock, session_id, active_app.as_deref(), t_ms, s_ms).await;
            results.push(res);
            completed += 1;
            continue;
        }

        if op == "activate" {
            let target = step
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            active_app = (!target.is_empty()).then_some(target.clone());
            step["session"] = json!(session_id);
            let mut res = agent_rpc(sock, &step).await?;
            if res.get("ok") == Some(&Value::Bool(false))
                && res
                    .get("error")
                    .and_then(Value::as_str)
                    .is_some_and(|e| e.contains("unknown op"))
            {
                let wins = agent_rpc(
                    sock,
                    &json!({
                        "op": "windows",
                        "app": target,
                        "onScreenOnly": true,
                        "limit": 10,
                        "session": session_id,
                    }),
                )
                .await?;
                if let Some(b) = wins
                    .get("windows")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.first())
                    .and_then(|w| w.get("bounds"))
                    .and_then(Value::as_array)
                    .filter(|b| b.len() == 4)
                {
                    let bx = b[0].as_f64().unwrap_or(0.0);
                    let by = b[1].as_f64().unwrap_or(0.0);
                    let bw = b[2].as_f64().unwrap_or(100.0);
                    let bh = b[3].as_f64().unwrap_or(40.0);
                    let tx = (bx + (bw * 0.5).min(140.0)).round();
                    let ty = (by + (bh * 0.5).min(14.0)).round();
                    res = agent_rpc(
                        sock,
                        &json!({
                            "op": "click",
                            "x": tx,
                            "y": ty,
                            "session": session_id,
                        }),
                    )
                    .await?;
                } else {
                    res = json!({
                        "ok": false,
                        "outcome": "refused",
                        "reason": "not-found",
                        "error": "not-found",
                        "message": format!("no on-screen window found to activate '{target}' (upgrade/restart MultiCC Agent for native NSWorkspace activation)"),
                    });
                }
            }
            let ok = res.get("ok") == Some(&Value::Bool(true));
            results.push(res.clone());
            if ok {
                completed += 1;
            } else if stop_on_error {
                stopped_reason = res
                    .get("reason")
                    .or_else(|| res.get("error"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some("step-failed".to_string()));
                break;
            }
            continue;
        }

        let live_fallback = step
            .as_object_mut()
            .and_then(|o| o.remove("liveFallback"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if op == "click-el" {
            step["op"] = json!("click");
        }
        step["session"] = json!(session_id);
        step["yieldOnMouseMove"] = json!(yield_on_mouse_move);

        if op == "see" {
            let res = agent_rpc(sock, &step).await?;
            let ok = res.get("ok") == Some(&Value::Bool(true));
            results.push(format_compact_see(&res, 40));
            if ok {
                completed += 1;
            } else if stop_on_error {
                stopped_reason = Some("see-failed".to_string());
                break;
            }
            continue;
        }

        let mut res = run_compat_step(sock, session_id, yield_on_mouse_move, &step).await?;

        let needs_see_refresh = res.get("ok") == Some(&Value::Bool(false))
            && ((live_fallback && res.get("reason").and_then(Value::as_str) == Some("not-found"))
                || (res.get("reason").and_then(Value::as_str) == Some("stale")
                    && res
                        .get("message")
                        .and_then(Value::as_str)
                        .is_some_and(|m| m.contains("already drove an action"))));

        if needs_see_refresh {
            let mut see_req = json!({"op": "see", "session": session_id});
            if let Some(ref a) = active_app {
                see_req["app"] = json!(a);
            }
            let refreshed = agent_rpc(sock, &see_req).await?;
            if refreshed.get("ok") == Some(&Value::Bool(true)) {
                res = run_compat_step(sock, session_id, yield_on_mouse_move, &step).await?;
            }
        }

        let ok = res.get("ok") == Some(&Value::Bool(true))
            && (op != "verify" || res.get("passed") != Some(&Value::Bool(false)));
        results.push(res.clone());
        if ok {
            completed += 1;
        } else if stop_on_error {
            stopped_reason = res
                .get("reason")
                .or_else(|| res.get("error"))
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    Some(
                        if op == "verify" {
                            "verify-failed"
                        } else {
                            "step-failed"
                        }
                        .to_string(),
                    )
                });
            break;
        }
    }

    if stopped_reason.is_none() && has_mutation && settle_ms > 0 && !ended_with_wait {
        let settle_res = wait_stable_fallback(
            sock,
            session_id,
            active_app.as_deref(),
            settle_timeout_ms,
            settle_ms,
        )
        .await;
        results.push(settle_res);
    }

    let all_ok = stopped_reason.is_none() && completed == total;
    let mut reply = json!({
        "ok": all_ok,
        "completed": completed,
        "total": total,
        "results": results,
    });
    if let Some(reason) = stopped_reason {
        reply["stoppedReason"] = json!(reason);
    }
    Ok(reply)
}

#[cfg(unix)]
async fn run_compat_step(
    sock: &Path,
    session_id: &str,
    yield_on_mouse_move: bool,
    s: &Value,
) -> Result<Value, Error> {
    let step_op = s.get("op").and_then(Value::as_str).unwrap_or("");
    if matches!(
        step_op,
        "move"
            | "click"
            | "scroll"
            | "drag"
            | "type"
            | "press"
            | "set"
            | "type-secret"
            | "set-secret"
            | "overlay"
            | "verify"
    ) {
        let b = agent_rpc(
            sock,
            &json!({
                "op": "batch",
                "session": session_id,
                "steps": [s],
                "stopOnError": true,
                "yieldOnMouseMove": yield_on_mouse_move,
            }),
        )
        .await?;
        if let Some(first) = b
            .get("results")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
        {
            return Ok(first.clone());
        }
        return Ok(b);
    }
    agent_rpc(sock, s).await
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn compat_sequence_auto_refreshes_single_use_build14_snapshot() {
        let nonce: String = multicc_core::random_id::random_uuid_v4()
            .unwrap_or_else(|_| "x1234567".into())
            .chars()
            .take(8)
            .collect();
        let sock_path =
            PathBuf::from("/tmp").join(format!("mca-{}-{nonce}.sock", std::process::id()));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).expect("bind mock agent.sock");
        let see_calls = Arc::new(AtomicUsize::new(0));
        let action_calls = Arc::new(AtomicUsize::new(0));

        let see_counter = see_calls.clone();
        let act_counter = action_calls.clone();
        let server = tokio::spawn(async move {
            let mut snapshot_used = false;
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    continue;
                }
                let req: Value = serde_json::from_str(line.trim()).unwrap();
                let op = req["op"].as_str().unwrap_or("");
                let resp = match op {
                    "lease" => json!({"ok": true}),
                    "see" => {
                        see_counter.fetch_add(1, Ordering::SeqCst);
                        snapshot_used = false;
                        json!({
                            "ok": true,
                            "snapshot": "ps1_mock",
                            "app": "Feishu",
                            "pid": 100,
                            "window": "搜索",
                            "elements": [
                                {"id": "elem_1", "role": "AXTextField", "description": "搜索", "x": 10, "y": 20, "width": 200, "height": 28, "enabled": true},
                                {"id": "elem_2", "role": "AXButton", "title": "发送", "x": 220, "y": 20, "width": 60, "height": 28, "enabled": true}
                            ]
                        })
                    }
                    "batch" => {
                        let step = &req["steps"][0];
                        if snapshot_used {
                            json!({
                                "ok": false,
                                "completed": 0,
                                "total": 1,
                                "stoppedReason": "stale",
                                "results": [{
                                    "ok": false,
                                    "outcome": "refused",
                                    "reason": "stale",
                                    "message": "snapshot already drove an action; run see again"
                                }]
                            })
                        } else {
                            snapshot_used = true;
                            let n = act_counter.fetch_add(1, Ordering::SeqCst) + 1;
                            json!({
                                "ok": true,
                                "completed": 1,
                                "total": 1,
                                "results": [{
                                    "ok": true,
                                    "outcome": "confirmed_change",
                                    "stepIndex": n,
                                    "op": step["op"]
                                }]
                            })
                        }
                    }
                    _ => json!({"ok": false, "error": format!("unknown op: {op}")}),
                };
                let out = format!("{resp}\n");
                let _ = stream.write_all(out.as_bytes()).await;
            }
        });

        let steps = vec![
            json!({"op": "set", "on": "elem_1", "snapshot": "latest", "value": "周报"}),
            json!({"op": "click", "on": "elem_2", "snapshot": "latest"}),
        ];
        let reply = execute_compat_sequence(
            &sock_path,
            "sess-1",
            steps,
            Some("Feishu".to_string()),
            40,
            200,
            true,
            true,
            true,
        )
        .await
        .expect("compat sequence");

        server.abort();
        let _ = std::fs::remove_file(&sock_path);
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["completed"], 2);
        assert_eq!(reply["total"], 2);
        assert_eq!(action_calls.load(Ordering::SeqCst), 2);
        assert!(
            see_calls.load(Ordering::SeqCst) >= 2,
            "expected automatic see refresh + settle probe"
        );
    }
}
