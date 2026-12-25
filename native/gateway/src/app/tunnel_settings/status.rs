//! Read-only probes used by the tunnel settings screen.
use super::{config, App};
use crate::app::{express, host_read::Route};
use axum::{body::Body, http::Response};
use multicc_core::sakura_launcher;
use serde_json::{json, Value};
use std::{io, net::IpAddr, path::PathBuf, process::Output, time::Duration};

pub(in crate::app) async fn read(
    app: &App,
    ctx: &express::RequestCtx,
    route: Route,
) -> Response<Body> {
    let value = match route {
        Route::Funnel => match tailscale(&["funnel", "status"]).await {
            Ok(output) if output.status.success() => {
                json!({"status": String::from_utf8_lossy(&output.stdout).trim()})
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => json!({"status":""}),
            _ => return express::error(ctx, 500, "tailscale funnel status failed"),
        },
        Route::Ipv6 => match ipv6().await {
            Ok(value) => value,
            Err(_) => return express::error(ctx, 500, "cannot read network interfaces"),
        },
        Route::Sakurafrp => match config(app).await {
            Ok(cfg) => sakura_status(&cfg["sakurafrp"], app).await,
            Err(_) => return express::error(ctx, 500, "cannot read tunnel settings"),
        },
        _ => unreachable!("tunnel status read"),
    };
    express::json(ctx, 200, &value, &[("Cache-Control", "no-store")])
}

pub(super) fn tailscale_bin() -> Option<PathBuf> {
    super::find_binary("tailscale", &[])
}

async fn tailscale(args: &[&str]) -> io::Result<Output> {
    let program = tokio::task::spawn_blocking(tailscale_bin)
        .await?
        .ok_or(io::ErrorKind::NotFound)?;
    tokio::time::timeout(
        Duration::from_secs(15),
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await?
}

async fn ipv6() -> io::Result<Value> {
    let addresses = tokio::task::spawn_blocking(|| -> io::Result<Vec<Value>> {
        Ok(if_addrs::get_if_addrs()?
            .into_iter()
            .filter_map(|interface| {
                let IpAddr::V6(ip) = interface.ip() else {
                    return None;
                };
                // Global unicast. Skip loopback, link-local, ULA and multicast.
                (ip.segments()[0] & 0xe000 == 0x2000)
                    .then(|| json!({"iface":interface.name,"address":ip.to_string()}))
            })
            .collect())
    })
    .await??;
    let result = tailscale(&["netcheck"]).await;
    let available = !matches!(&result, Err(e) if e.kind() == io::ErrorKind::NotFound);
    let mut ipv6 = None;
    let mut detail = String::new();
    let mut derp = String::new();
    if let Ok(out) = result {
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        for line in text.lines() {
            let Some((key, value)) = line
                .trim()
                .trim_start_matches(['-', '*'])
                .trim()
                .split_once(':')
            else {
                continue;
            };
            let value = value.trim();
            if key.eq_ignore_ascii_case("IPv6") {
                ipv6 = match value.split(|c: char| !c.is_alphabetic()).next() {
                    Some(s) if s.eq_ignore_ascii_case("yes") => Some(true),
                    Some(s) if s.eq_ignore_ascii_case("no") => Some(false),
                    _ => None,
                };
                detail = value.to_owned();
            } else if key.eq_ignore_ascii_case("Nearest DERP") {
                derp = value.to_owned();
            }
        }
    }
    let has_v6 = !addresses.is_empty();
    Ok(json!({"host":{"hasGlobalV6":has_v6,"addresses":addresses},
        "tailscale":{"available":available,"ipv6":ipv6,"detail":detail,"nearestDerp":derp},
        "directReady":has_v6 && (!available || ipv6 == Some(true))}))
}

async fn sakura_status(cfg: &Value, app: &App) -> Value {
    let token = match cfg["authtoken"].as_str().filter(|s| !s.is_empty()) {
        Some(token) => Some(token.to_owned()),
        None if cfg!(target_os = "macos") => {
            sakura_launcher::read_launcher_token_bounded(
                sakura_launcher::default_config_path(&app.home_dir),
                sakura_launcher::DEFAULT_FS_PROBE_TIMEOUT,
            )
            .await
        }
        None => None,
    };
    let Some(token) = token else {
        return json!({"ok":false,"reason":"no_token"});
    };
    let fetch = async {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("multicc")
            .build()?;
        let request = |endpoint| {
            let request = client
                .get(format!("https://api.natfrp.com/v4/{endpoint}"))
                .bearer_auth(&token);
            async move {
                request
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await
            }
        };
        tokio::try_join!(request("user/info"), request("tunnels"), request("nodes"))
    };
    match fetch.await {
        Ok((user, tunnels, nodes)) => sakura_view(&user, &tunnels, &nodes, &cfg["url"]),
        Err(e) => {
            let message = match e.status() {
                Some(status) => format!("SakuraFrp API 返回 HTTP {}", status.as_u16()),
                None if e.is_timeout() => "SakuraFrp API 请求超时".into(),
                None => "无法读取 SakuraFrp API 响应".into(),
            };
            json!({"ok":false,"reason":"api_error","message":message})
        }
    }
}

fn id_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn tunnel_access(tunnel: &Value, nodes: &Value) -> Value {
    let node_id = id_text(&tunnel["node"]);
    let node = &nodes[&node_id];
    let host = node["host"].as_str().unwrap_or_default();
    let remote = id_text(&tunnel["remote"]);
    let auto_https = tunnel["extra"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase()
        .contains("auto_https");
    let authority = (!host.is_empty() && !remote.is_empty()).then(|| format!("{host}:{remote}"));
    let public_url = authority
        .as_ref()
        .filter(|_| !auto_https)
        .map(|s| format!("http://{s}"));
    let reason = match (&authority, auto_https) {
        (None, _) => Some("missing_remote_or_node_host"),
        (Some(_), true) => Some("auto_https_requires_bound_nyat_domain"),
        _ => None,
    };
    json!({
        "tunnelId": tunnel["id"], "name": tunnel["name"], "type": tunnel["type"],
        "online": multicc_core::js::serde::truthy(&tunnel["online"]),
        "remote": remote, "nodeId": node_id, "nodeHost": host, "nodeName": node["name"],
        "autoHttps": auto_https, "authority": authority, "publicUrl": public_url,
        "needsBoundDomain": authority.is_some() && auto_https, "reason": reason,
    })
}

fn sakura_view(user: &Value, tunnels: &Value, nodes: &Value, url: &Value) -> Value {
    let tunnels = tunnels.as_array().map(Vec::as_slice).unwrap_or_default();
    let access = tunnels
        .iter()
        .find(|t| multicc_core::js::serde::truthy(&t["online"]))
        .or(tunnels.first())
        .map(|t| tunnel_access(t, nodes))
        .unwrap_or(Value::Null);
    json!({
        "ok": true,
        "user": {
            "id": user["id"], "name": user["name"], "realname": user["realname"],
            "groupName": user["group"]["name"], "tunnelCount": user["tunnels"],
            "trafficUsed": user["traffic"][0], "trafficTotal": user["traffic"][1],
            "signed": multicc_core::js::serde::truthy(&user["sign"]["signed"]), "signDays": user["sign"]["days"],
        },
        "access": access, "tunnelCount": tunnels.len(), "configUrl": url,
        "needsBoundDomain": access["needsBoundDomain"] == true,
    })
}
