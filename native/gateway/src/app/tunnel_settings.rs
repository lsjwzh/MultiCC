//! The standalone gateway reads and patches the same tunnel-config.json as the
//! source installation. The public settings view never carries provider keys.
use super::{express, App};
use axum::{body::Body, http::Response};
use multicc_core::{
    js::string::{js_trim, utf16_len},
    state_file,
};
use serde_json::{json, Value};
use std::{
    io,
    path::{Path, PathBuf},
};

mod status;
pub(super) use status::read as read_status;

const PROVIDERS: [&str; 5] = ["phddns", "tailscale", "natapp", "cpolar", "sakurafrp"];
const LIMITS: [(&str, u32, u32, u32); 4] = [
    ("intervalSec", 10, 2_147_483, 30),
    ("failThreshold", 1, 100, 2),
    ("restartCooldownSec", 0, 86_400, 120),
    ("maxRestartsPerHour", 1, 100, 5),
];

fn default_command(provider: &str) -> Option<&'static str> {
    match provider {
        "natapp" => Some("natapp -authtoken={authtoken}"),
        "cpolar" => Some("cpolar http {port}"),
        "sakurafrp" => Some("frpc -f {authtoken}"),
        _ => None,
    }
}

fn defaults() -> Value {
    let mut cfg = json!({});
    for name in PROVIDERS {
        let mut provider = json!({"enabled":false, "monitorOnly":false, "url":""});
        if let Some(cmd) = default_command(name) {
            provider["authtoken"] = json!("");
            provider["port"] = json!(3000);
            provider["startCmd"] = json!(cmd);
        } else if name == "tailscale" {
            provider["funnel"] = json!(false);
            provider["funnelPort"] = json!(3000);
        }
        cfg[name] = provider;
    }
    for (key, _, _, value) in LIMITS {
        cfg[key] = json!(value);
    }
    cfg
}

fn read_config(path: &Path) -> io::Result<Value> {
    let mut cfg = defaults();
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cfg),
        Err(e) => return Err(e),
    };
    let stored: serde_json::Map<String, Value> = serde_json::from_slice(&bytes)?;
    for (key, value) in stored {
        if PROVIDERS.contains(&key.as_str()) {
            let fields = value.as_object().ok_or(io::ErrorKind::InvalidData)?;
            cfg[&key].as_object_mut().unwrap().extend(fields.clone());
        } else {
            cfg[key] = value;
        }
    }
    Ok(cfg)
}

pub(super) async fn config(app: &App) -> io::Result<Value> {
    let path = app.data_root.join("tunnel-config.json");
    tokio::task::spawn_blocking(move || read_config(&path)).await?
}

pub(super) async fn public_enabled(app: &App) -> io::Result<bool> {
    let cfg = config(app).await?;
    Ok(cfg["tailscale"]["funnel"] == true
        || PROVIDERS.iter().any(|name| cfg[name]["enabled"] == true))
}

fn public_config(mut cfg: Value) -> Value {
    for name in ["sakurafrp", "natapp", "cpolar"] {
        let token = cfg[name].as_object_mut().unwrap().remove("authtoken");
        cfg[name]["hasAuthtoken"] = json!(token
            .as_ref()
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()));
    }
    cfg
}

fn number(value: &Value, key: &str, min: u32, max: u32) -> Result<Value, String> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0. && (f64::from(min)..=f64::from(max)).contains(n))
        .map(|n| json!(n as u32))
        .ok_or_else(|| format!("{key} must be an integer between {min} and {max}"))
}

fn apply_patch(cfg: &mut Value, body: &Value) -> Result<(), String> {
    for (key, min, max, _) in LIMITS {
        if let Some(value) = body.get(key) {
            cfg[key] = number(value, key, min, max)?;
        }
    }
    for name in PROVIDERS {
        let Some(fields) = body[name].as_object() else {
            continue;
        };
        let provider = &mut cfg[name];
        for key in ["enabled", "monitorOnly"] {
            if let Some(value) = fields.get(key).and_then(Value::as_bool) {
                provider[key] = json!(value);
            }
        }
        if let Some(url) = fields.get("url").and_then(Value::as_str).map(js_trim) {
            if !url.is_empty()
                && (url.contains(['\r', '\n', '\0'])
                    || utf16_len(url) > 2048
                    || !url::Url::parse(url)
                        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()))
            {
                return Err(format!("{name}.url must be an http(s) URL"));
            }
            provider["url"] = json!(url);
        }
        if default_command(name).is_none() {
            continue;
        }
        for key in ["authtoken", "startCmd"] {
            if let Some(text) = fields.get(key).and_then(Value::as_str).map(js_trim) {
                if text.contains(['\r', '\n', '\0'])
                    || utf16_len(text) > 4096
                    || (key == "startCmd" && text.is_empty())
                {
                    return Err(format!("{name}.{key} is invalid"));
                }
                provider[key] = json!(text);
            }
        }
        if let Some(port) = fields.get("port") {
            provider["port"] = number(port, &format!("{name}.port"), 1, 65_535)?;
        }
    }
    Ok(())
}

pub(super) async fn save(
    app: &App,
    ctx: &express::RequestCtx,
    body: Value,
    write_guard: tokio::sync::OwnedMutexGuard<()>,
) -> Response<Body> {
    // This runs under host_ops_write, after any queued password change.
    let has_token = app
        .auth
        .with_local_runtime(|auth| !auth.secret.is_empty())
        .unwrap_or(false);
    if !has_token && PROVIDERS.iter().any(|name| body[name]["enabled"] == true) {
        return express::json(
            ctx,
            400,
            &json!({"error":"开启外网访问前必须先设置 ACCESS_TOKEN"}),
            &[],
        );
    }
    let path = app.data_root.join("tunnel-config.json");
    let saved = tokio::task::spawn_blocking(move || -> io::Result<Result<Value, String>> {
        // Keep the read-modify-write serialized even if the HTTP client disconnects.
        let _guard = write_guard;
        let mut cfg = read_config(&path)?;
        if let Err(error) = apply_patch(&mut cfg, &body) {
            return Ok(Err(error));
        }
        state_file::write_json_atomic(&path, &cfg)?;
        Ok(Ok(public_config(cfg)))
    })
    .await;
    match saved {
        Ok(Ok(Ok(cfg))) => express::json(ctx, 200, &json!({"ok":true, "config":cfg}), &[]),
        Ok(Ok(Err(error))) => express::json(ctx, 400, &json!({"error":error}), &[]),
        _ => express::error(ctx, 500, "cannot save tunnel settings"),
    }
}

fn find_binary(program: &str, extra: &[PathBuf]) -> Option<PathBuf> {
    let filename = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    extra
        .iter()
        .cloned()
        .chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
                .filter(|dir| !dir.as_os_str().is_empty())
                .map(|dir| dir.join(&filename)),
        )
        .chain(
            ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin"]
                .map(|dir| Path::new(dir).join(&filename)),
        )
        .find(|p| crate::cli_bin::is_runnable_file(p))
}

pub(super) async fn settings(app: &App, ctx: &express::RequestCtx) -> Response<Body> {
    let path = app.data_root.join("tunnel-config.json");
    let bin = multicc_core::ssh_tunnel::state_dir(&app.data_root, &app.package_root, &app.home_dir)
        .join("bin");
    let home = app.home_dir.clone();
    let status = tokio::task::spawn_blocking(move || -> io::Result<Value> {
        let cfg = read_config(&path)?;
        let launcher = cfg!(target_os = "macos")
            && cfg["sakurafrp"]["startCmd"].as_str() == default_command("sakurafrp")
            && (Path::new("/Applications/SakuraLauncher.app").is_dir()
                || home.join("Applications/SakuraLauncher.app").is_dir());
        let frpc = bin.join(format!("frpc{}", std::env::consts::EXE_SUFFIX));
        let availability = json!({
            "phddns":Path::new("/Applications/PhDDNS.app").is_dir(),
            "tailscale":status::tailscale_bin().is_some(),
            "natapp":find_binary("natapp", &[PathBuf::from("/opt/natapp/natapp")]).is_some(),
            "cpolar":find_binary("cpolar", &[]).is_some(),
            "sakurafrp":launcher || find_binary("frpc", &[frpc]).is_some(),
        });
        // The standalone gateway has no background repair loop. Only report
        // observations actually made by this instance.
        Ok(json!({"config":public_config(cfg), "availability":availability, "monitorRunning":false, "providers":{}}))
    }).await;
    match status {
        Ok(Ok(value)) => express::json(ctx, 200, &value, &[("Cache-Control", "no-store")]),
        _ => express::error(ctx, 500, "cannot read tunnel settings"),
    }
}
