use crate::chrome as CH;
use crate::client;
use crate::error::{MbError, MbResult};
use crate::gateway;
use crate::iso_commands;
use crate::isolation;
use crate::main_chrome;
use crate::paths as P;
use crate::seed;
use crate::version::VERSION;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use url::Url;

pub fn profile_exists(name: &str) -> bool {
    if name == main_chrome::MAIN_NAME {
        return true;
    }
    if let Ok(cfg) = P::config_path(name) {
        if cfg.is_file() {
            return true;
        }
    }
    if let Ok(dir) = P::profile_dir(name) {
        if dir.is_dir() {
            return true;
        }
    }
    false
}

pub fn profile_names() -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(P::profile_config_dir()) {
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') {
                continue;
            }
            if let Some(stem) = fname.strip_suffix(".json") {
                if P::validate_name(stem) && stem != main_chrome::MAIN_NAME {
                    set.insert(stem.to_string());
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(P::default_profile_root()) {
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if fname.starts_with('.') {
                continue;
            }
            if P::validate_name(&fname) && fname != main_chrome::MAIN_NAME {
                set.insert(fname);
            }
        }
    }
    let mut out = vec![main_chrome::MAIN_NAME.to_string()];
    out.extend(set);
    out
}

pub async fn profiles() -> MbResult<Value> {
    let names = profile_names();
    let mut items = Vec::with_capacity(names.len());
    let mut headed_windows: Vec<String> = Vec::new();
    let mut lines = Vec::new();

    for name in names {
        let ping = client::ping_once(&name).await;
        let cfg = P::config_path(&name).ok().and_then(|p| P::read_json(&p));
        let state = P::state_path(&name).ok().and_then(|p| P::read_json(&p));
        let running = ping.is_some();
        let attach_only = ping
            .as_ref()
            .and_then(|p| p.get("attachOnly").and_then(Value::as_bool))
            .or_else(|| {
                cfg.as_ref()
                    .and_then(|c| c.get("attachOnly").and_then(Value::as_bool))
            })
            .unwrap_or(false);
        let is_main = name == main_chrome::MAIN_NAME;
        let chrome_pid = ping
            .as_ref()
            .and_then(|p| p.get("chromePid").and_then(Value::as_u64))
            .or_else(|| {
                state
                    .as_ref()
                    .and_then(|s| s.get("chromePid").and_then(Value::as_u64))
            })
            .map(|p| p as u32);
        let chrome_alive = chrome_pid.map(P::process_alive).unwrap_or(false);
        let live_headed = !is_main
            && !attach_only
            && (running || chrome_alive)
            && ping
                .as_ref()
                .and_then(|p| p.get("headed").and_then(Value::as_bool))
                .or_else(|| {
                    state
                        .as_ref()
                        .and_then(|s| s.get("headed").and_then(Value::as_bool))
                })
                .unwrap_or(false);

        if live_headed {
            headed_windows.push(name.clone());
        }
        let kind = if is_main {
            "main"
        } else if attach_only {
            "attach"
        } else {
            "managed"
        };
        let status_label = if running { "running" } else { "stopped" };
        let badge = if live_headed {
            " [window on screen]"
        } else {
            ""
        };
        let user_data_dir = if is_main {
            main_chrome::main_user_data_dir()
                .to_string_lossy()
                .into_owned()
        } else {
            cfg.as_ref()
                .and_then(|c| c.get("userDataDir").and_then(Value::as_str))
                .map(str::to_string)
                .unwrap_or_else(|| {
                    P::profile_dir(&name)
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default()
                })
        };
        lines.push(format!("{name}  ({kind}, {status_label}){badge}"));
        items.push(json!({
            "name": name,
            "kind": kind,
            "userDataDir": user_data_dir,
            "running": running,
            "headed": live_headed,
            "attachOnly": attach_only,
            "chromeAlive": chrome_alive,
            "ping": ping,
        }));
    }

    if !headed_windows.is_empty() {
        lines.push(format!(
            "headed windows ({}): {} — reuse them in place; do not restart or switch mode",
            headed_windows.len(),
            headed_windows.join(", ")
        ));
    }

    Ok(json!({
        "text": lines.join("\n"),
        "profiles": items,
    }))
}

pub async fn doctor() -> MbResult<Value> {
    let os_ver = CH::os_version();
    let tier = CH::macos_tier(os_ver.as_deref());
    let arch = CH::host_arch();
    let candidates = CH::discover_browsers();
    let (chosen, chosen_error) = match CH::choose_browser(None) {
        Ok(c) => (Some(serde_json::to_value(c).unwrap_or(Value::Null)), None),
        Err(e) => (None, Some(e.message)),
    };
    let main_info = main_chrome::inspect(None).await;
    let env = P::env_map();
    let gw_info = gateway::inspect(&env).await;
    let profs = profiles().await?;

    let mut lines = vec![
        format!("mbrowser {VERSION} (rust)"),
        format!(
            "os: {} {} (tier={}, arch={arch})",
            std::env::consts::OS,
            os_ver.as_deref().unwrap_or("unknown"),
            tier
        ),
        format!("state: {}", P::state_dir().display()),
        format!("profiles-root: {}", P::default_profile_root().display()),
        format!(
            "main Chrome: running={} debuggable={} dir={}",
            main_info.running, main_info.debuggable, main_info.dir
        ),
        format!(
            "gateway (multicc-cdpd): running={} socket={}",
            gw_info
                .get("running")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            gw_info.get("socket").and_then(Value::as_str).unwrap_or("")
        ),
    ];
    if let Some(ref c) = chosen {
        lines.push(format!(
            "chosen browser: {}",
            c.get("path").and_then(Value::as_str).unwrap_or("")
        ));
    } else if let Some(ref err) = chosen_error {
        lines.push(format!("chosen browser: none ({err})"));
    }
    if let Some(pt) = profs.get("text").and_then(Value::as_str) {
        lines.push(format!("profiles:\n{pt}"));
    }

    Ok(json!({
        "text": lines.join("\n"),
        "os": {
            "platform": std::env::consts::OS,
            "version": os_ver,
            "tier": tier,
            "arch": arch,
        },
        "runtime": "rust",
        "version": VERSION,
        "candidates": candidates,
        "chosen": chosen,
        "chosenError": chosen_error,
        "profiles": profs.get("profiles").cloned().unwrap_or_else(|| json!([])),
        "main": main_info,
        "gateway": gw_info,
    }))
}

#[derive(Debug, Default)]
pub struct StartArgs {
    pub create: bool,
    pub blank: bool,
    pub headed: bool,
    pub headless: bool,
    pub force: bool,
    pub mock_keychain: bool,
    pub browser: Option<String>,
    pub startup_timeout: Option<f64>,
}

pub async fn start(name: &str, args: StartArgs, url: Option<&str>) -> MbResult<Value> {
    if isolation::is_iso_ref(name) {
        return iso_commands::start_env(name, url).await;
    }
    P::require_name(name)?;

    if name == main_chrome::MAIN_NAME {
        if args.headed
            || args.headless
            || args.browser.is_some()
            || args.mock_keychain
            || args.blank
        {
            return Err(MbError::usage(
                "main profile uses the user's everyday Chrome and rejects --headed/--headless/--browser/--mock-keychain/--blank",
            ));
        }
        let mut opts = json!({});
        if let Some(t) = args.startup_timeout {
            opts["startupTimeout"] = json!(t);
        }
        let ping = client::ensure_daemon(name, &opts).await?;
        let status = client::call(name, "status", json!({}), None, None, Some(&opts), None).await?;
        return Ok(json!({
            "text": format!("started main (everyday Chrome via multicc-cdpd)"),
            "ping": ping,
            "status": status,
            "restarted": Value::Null,
            "config": Value::Null,
        }));
    }

    if args.headed && args.headless {
        return Err(MbError::usage("cannot pass both --headed and --headless"));
    }

    let exists = profile_exists(name);
    if !exists && !args.create {
        return Err(MbError::new(
            "not_created",
            format!(
                "profile {name} does not exist; create it with `mbrowser start {name} --create`"
            ),
        ));
    }

    let mut seeded_cookies: Option<Vec<Value>> = None;
    if !exists && !args.blank {
        seeded_cookies = Some(seed::export_main_cookies().await?);
    }

    let cfg_path = P::config_path(name)?;
    let user_data_dir = P::profile_dir(name)?;
    let mut cfg = P::read_json(&cfg_path).unwrap_or_else(|| {
        json!({
            "profile": name,
            "userDataDir": user_data_dir.to_string_lossy(),
            "attachOnly": false,
        })
    });
    if let Some(obj) = cfg.as_object_mut() {
        obj.insert("profile".into(), json!(name));
        obj.entry("userDataDir".to_string())
            .or_insert_with(|| json!(user_data_dir.to_string_lossy()));
        obj.insert("attachOnly".into(), json!(false));
        if let Some(ref b) = args.browser {
            obj.insert("browser".into(), json!(b));
        }
        if args.mock_keychain {
            obj.insert("mockKeychain".into(), json!(true));
        }
    }
    P::write_json(&cfg_path, &cfg)?;

    let mut opts = json!({
        "headed": args.headed,
        "mockKeychain": args.mock_keychain,
    });
    if let Some(ref b) = args.browser {
        opts["browser"] = json!(b);
    }
    if let Some(t) = args.startup_timeout {
        opts["startupTimeout"] = json!(t);
    }

    let ping = client::ensure_daemon(name, &opts).await?;
    let mut restarted = Value::Null;
    if args.headed || args.headless {
        let cur_headed = ping.get("headed").and_then(Value::as_bool).unwrap_or(false);
        let want_headed = args.headed;
        if cur_headed != want_headed {
            restarted = client::call(
                name,
                "set-mode",
                json!({
                    "headed": want_headed,
                    "force": args.force,
                    "owner": isolation::session_owner(),
                }),
                None,
                None,
                Some(&opts),
                None,
            )
            .await?;
        }
    }

    let mut seeded_summary = Value::Null;
    if let Some(cookies) = seeded_cookies {
        let imp = client::call(
            name,
            "import-cookies",
            json!({ "cookies": cookies }),
            None,
            None,
            Some(&opts),
            Some(300_000),
        )
        .await?;
        let _ = P::write_file_0600(&user_data_dir.join(P::SEEDED_MARKER), "1\n");
        let record = json!({
            "from": "main",
            "status": "done",
            "cookies": imp.get("imported").cloned().unwrap_or(json!(0)),
            "failed": imp.get("failed").cloned().unwrap_or(json!(0)),
            "at": chrono::Utc::now().to_rfc3339(),
        });
        if let Some(obj) = cfg.as_object_mut() {
            obj.insert("seed".into(), record.clone());
        }
        let _ = P::write_json(&cfg_path, &cfg);
        seeded_summary = record;
    }

    let status = client::call(name, "status", json!({}), None, None, Some(&opts), None).await?;
    let mode = if status
        .get("headed")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        "headed"
    } else {
        "headless"
    };
    Ok(json!({
        "text": format!("started {name} ({mode})"),
        "ping": ping,
        "status": status,
        "restarted": restarted,
        "config": cfg,
        "seeded": seeded_summary,
    }))
}

pub async fn login(name: &str, mut args: StartArgs, url: Option<&str>) -> MbResult<Value> {
    if isolation::is_iso_ref(name) {
        return Err(MbError::usage(
            "login is not used for isolation environments",
        ));
    }
    P::require_name(name)?;
    if name != main_chrome::MAIN_NAME {
        args.headed = true;
        args.headless = false;
    }
    let started = start(name, args, None).await?;
    let opened = if let Some(u) = url.filter(|s| !s.is_empty()) {
        client::call(
            name,
            "open",
            json!({ "url": u, "newTab": true }),
            None,
            None,
            None,
            None,
        )
        .await?
    } else {
        Value::Null
    };
    let text = if name == main_chrome::MAIN_NAME {
        format!(
            "main Chrome ready for user login{}",
            url.map(|u| format!(" ({u})")).unwrap_or_default()
        )
    } else {
        format!(
            "profile {name} open in a headed window for login — after the user finishes, keep working in this same window; do not restart or close this browser"
        )
    };
    Ok(json!({
        "text": text,
        "started": started,
        "opened": opened,
    }))
}

pub async fn attach(name: &str, cdp_url: Option<&str>) -> MbResult<Value> {
    if isolation::is_iso_ref(name) {
        return Err(MbError::usage(
            "attach is not used for isolation environments",
        ));
    }
    P::require_name(name)?;
    let raw = cdp_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MbError::usage("attach needs --cdp-url http://127.0.0.1:PORT"))?;
    let parsed =
        Url::parse(raw).map_err(|_| MbError::usage(format!("invalid --cdp-url: {raw}")))?;
    let host = parsed.host_str().unwrap_or("");
    if !matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]") {
        return Err(MbError::usage(format!(
            "--cdp-url must point to loopback (127.0.0.1 / localhost / ::1), got {host}"
        )));
    }

    let mut retired = Value::Null;
    if let Some(running) = client::ping_once(name).await {
        let old_url = running
            .get("cdpUrl")
            .and_then(Value::as_str)
            .map(str::to_string);
        let same_url = old_url.as_deref() == Some(raw);
        let was_attach = running
            .get("attachOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !same_url || !was_attach {
            let _ = client::shutdown_once(name, was_attach).await;
            if let Ok(sock) = P::socket_path(name) {
                let _ = client::wait_for_socket_gone(&sock, 5_000).await;
            }
            retired = json!({
                "keepChrome": was_attach,
                "cdpUrl": old_url,
            });
        }
    }

    let cfg_path = P::config_path(name)?;
    let cfg = json!({
        "profile": name,
        "attachOnly": true,
        "cdpUrl": raw,
        "gateway": false,
    });
    P::write_json(&cfg_path, &cfg)?;

    let ping = client::ensure_daemon(name, &json!({})).await?;
    let status = client::call(name, "status", json!({}), None, None, None, None).await?;
    Ok(json!({
        "text": format!("attached {name} to {raw}"),
        "ping": ping,
        "status": status,
        "retired": retired,
    }))
}

pub async fn status(name: &str, all: bool) -> MbResult<Value> {
    if all {
        return profiles().await;
    }
    if isolation::is_iso_ref(name) {
        return iso_commands::status_env(name).await;
    }
    P::require_name(name)?;
    let cfg = P::config_path(name).ok().and_then(|p| P::read_json(&p));
    let state = P::state_path(name).ok().and_then(|p| P::read_json(&p));
    if let Some(ping) = client::ping_once(name).await {
        let detail = client::call(name, "status", json!({}), None, None, None, None).await?;
        return Ok(json!({
            "text": format!("{name}: running (pid={}, tabs={})", ping.get("pid").and_then(Value::as_u64).unwrap_or(0), ping.get("tabs").and_then(Value::as_u64).unwrap_or(0)),
            "running": true,
            "ping": ping,
            "status": detail,
            "config": cfg,
            "state": state,
        }));
    }
    if name == main_chrome::MAIN_NAME {
        let main = main_chrome::inspect(None).await;
        return Ok(json!({
            "text": format!("main: daemon stopped (everyday Chrome running={}, debuggable={})", main.running, main.debuggable),
            "running": false,
            "ping": Value::Null,
            "config": Value::Null,
            "state": state,
            "main": main,
        }));
    }
    Ok(json!({
        "text": format!("profile {name}: daemon down"),
        "running": false,
        "ping": Value::Null,
        "config": cfg,
        "state": state,
    }))
}

async fn stop_one(name: &str, keep_chrome_flag: bool) -> MbResult<bool> {
    let keep_chrome = keep_chrome_flag || name == main_chrome::MAIN_NAME;
    let sock = P::socket_path(name)?;
    let state_path = P::state_path(name)?;
    if client::ping_once(name).await.is_some() {
        let _ = client::shutdown_once(name, keep_chrome).await;
        let _ = client::wait_for_socket_gone(&sock, 5_000).await;
        if !keep_chrome {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if !state_path.exists() {
                    break;
                }
                let alive = P::read_json(&state_path)
                    .and_then(|s| s.get("chromePid").and_then(Value::as_u64))
                    .map(|p| P::process_alive(p as u32))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        return Ok(true);
    }

    if !keep_chrome {
        if let Some(st) = P::read_json(&state_path) {
            let attach_only = st
                .get("attachOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pid = st
                .get("chromePid")
                .and_then(Value::as_u64)
                .map(|p| p as u32);
            if !attach_only && pid.map(P::process_alive).unwrap_or(false) {
                let dir = st
                    .get("userDataDir")
                    .and_then(Value::as_str)
                    .map(PathBuf::from)
                    .unwrap_or_else(|| P::profile_dir(name).unwrap());
                let port = CH::read_dev_tools_active_port(&dir).map(|a| a.port);
                CH::stop_chrome(pid, port, &dir).await;
                let _ = fs::remove_file(&state_path);
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub async fn stop(name: &str, all: bool, keep_chrome: bool) -> MbResult<Value> {
    if !all && isolation::is_iso_ref(name) {
        return iso_commands::stop_env(name).await;
    }
    let targets = if all {
        profile_names()
    } else {
        P::require_name(name)?;
        vec![name.to_string()]
    };
    let mut stopped = Vec::new();
    for t in targets {
        if stop_one(&t, keep_chrome).await? {
            stopped.push(t);
        }
    }
    let text = if stopped.is_empty() {
        if all {
            "nothing running".to_string()
        } else {
            format!("profile {name}: already stopped")
        }
    } else if stopped.len() == 1 && stopped[0] == main_chrome::MAIN_NAME {
        "profile main: daemon stopped (everyday Chrome is untouched)".to_string()
    } else if stopped.len() == 1 {
        format!("profile {}: daemon stopped", stopped[0])
    } else {
        format!("daemon stopped: {}", stopped.join(", "))
    };
    Ok(json!({
        "text": text,
        "stopped": stopped,
    }))
}

pub async fn ping(name: &str) -> MbResult<Value> {
    if isolation::is_iso_ref(name) {
        return iso_commands::status_env(name).await;
    }
    P::require_name(name)?;
    let mut p = client::ensure_daemon(name, &json!({})).await?;
    let text = format!(
        "pong {name} (pid={}, version={})",
        p.get("pid").and_then(Value::as_u64).unwrap_or(0),
        p.get("version").and_then(Value::as_str).unwrap_or("")
    );
    if let Some(obj) = p.as_object_mut() {
        obj.insert("text".into(), json!(text));
    }
    Ok(p)
}
