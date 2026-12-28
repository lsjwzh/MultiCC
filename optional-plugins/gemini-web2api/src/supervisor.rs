//! 监督循环：周期性确保本地服务进程在跑、探活 Web2API、核对 keeper 账号与 peer 登录态，
//! 写 status.json 供面板读，并按持续时长发 alert / resolved 事件。
//!
//! 启停语义：服务进程是本插件拉起的子进程，本进程退出时一并停掉它（换进程重启后
//! 新进程会重新拉起）；面板 stop 把循环置为 held（保持停机不再被拉起），start 才解除。
//! 隔离出口绑定只在 isolation-bind 命令触发时发生（分配出口、建代理条目、绑账号），巡检不自动改绑定。

use crate::client;
use crate::config::Config;
use crate::log;
use crate::peer;
use crate::server;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const STATUS_FILE: &str = "status.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start,
    Stop,
    Restart,
    BindIsolation,
    UnbindIsolation,
    Shutdown,
}

pub struct Shared {
    pub config: Mutex<Config>,
    tx: Mutex<Option<Sender<Action>>>,
    pub stopping: AtomicBool,
    state: Mutex<Value>,
    notify: Option<Box<dyn Fn(Value) + Send + Sync>>,
    pub data_dir: PathBuf,
    /// 仅在面板或网关需要时读取，不放进周期巡检或 status.json。
    pub quota: client::quota::Cache,
    /// 本地服务子进程状态（supervisor 独占操作，其余只读摘要）。
    pub server: Mutex<server::ServerState>,
}

impl Shared {
    pub fn new(data_dir: PathBuf, cfg: Config, notify: Option<Box<dyn Fn(Value) + Send + Sync>>) -> Self {
        Self {
            config: Mutex::new(cfg),
            tx: Mutex::new(None),
            stopping: AtomicBool::new(false),
            state: Mutex::new(Value::Null),
            notify,
            data_dir,
            quota: client::quota::Cache::default(),
            server: Mutex::new(server::ServerState::new()),
        }
    }

    pub fn attach(&self, tx: Sender<Action>) {
        *self.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn send(&self, action: Action) -> bool {
        let guard = self.tx.lock().unwrap_or_else(|p| p.into_inner());
        match &*guard {
            Some(tx) => tx.send(action).is_ok(),
            None => false,
        }
    }

    pub fn state(&self) -> Value {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn set_state(&self, value: Value) {
        *self.state.lock().unwrap_or_else(|p| p.into_inner()) = value;
    }

    fn emit(&self, event: Value) {
        if let Some(notify) = &self.notify {
            notify(event);
        }
    }
}

pub fn epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

struct LoopState {
    held_stop: bool,
    tick: u64,
    since: HashMap<String, Instant>,
    alerted: HashSet<String>,
    last_isolation_action: Value,
    /// 已在本次进程生命周期内为已绑定身份拉起并对账过动态出口端口，避免机器重启后沿用死端口。
    isolation_ensured_identity: String,
    last_isolation_ensure_at: Option<Instant>,
}

fn evaluate_alert(
    shared: &Shared,
    ls: &mut LoopState,
    key: &str,
    active: bool,
    threshold_secs: u64,
    title: &str,
    body: &str,
) {
    if active {
        let first = ls.since.entry(key.to_string()).or_insert_with(Instant::now);
        if first.elapsed().as_secs() >= threshold_secs && !ls.alerted.contains(key) {
            ls.alerted.insert(key.to_string());
            shared.emit(json!({
                "event": "alert", "key": key, "level": "warn",
                "title": title, "body": body, "at": epoch_secs(),
            }));
            log::info(&format!("告警 {key}：{title}（{body}）"));
        }
    } else {
        ls.since.remove(key);
        if ls.alerted.remove(key) {
            shared.emit(json!({ "event": "resolved", "key": key, "at": epoch_secs() }));
            log::info(&format!("告警 {key} 已恢复"));
        }
    }
}

/// isolation-bind 的实际执行：分配出口 → 代理池建/找条目 → 把 keeper 账号绑到该条目。
fn do_bind(cfg: &Config) -> Result<Value, String> {
    let identity = cfg.isolation_identity.trim();
    if identity.is_empty() {
        return Err("还没有配置隔离身份：先在面板「隔离身份」填浏览器隔离的身份 id 并保存".to_string());
    }
    let egress = peer::isolation_egress(cfg, identity)?;
    let proxy_url = egress
        .get("proxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if proxy_url.is_empty() {
        return Err("egress 没有返回代理地址".to_string());
    }
    let name = cfg.isolation_proxy_name();
    let account = client::keeper_account(cfg)?;
    if account.get("found").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "Web2API 里还没有标签为 {} 的账号记录，先等 keeper 向本服务同步一次 Cookie",
            cfg.keeper_label
        ));
    }
    let existing = client::find_proxy_raw(cfg, &name)?;
    let (proxy_id, stale_id) = match existing {
        // URL 未变、仍启用且未达到冷却阈值（fail_count < 3）时直接复用原条目，避免单次超时触发删建抖动。
        Some((existing_id, existing_url, enabled, fail_count))
            if existing_id > 0 && existing_url == proxy_url && enabled && fail_count < 3 =>
        {
            (existing_id, None)
        }
        // 动态端口已变、被冷却禁用或连续失败达阈值：先新建并改绑账号，再删旧条目，避免删建窗口期账号指向悬空 proxy_id。
        Some((existing_id, _, _, _)) => {
            let new_id = client::create_proxy(cfg, &name, &proxy_url)?;
            let old = if existing_id > 0 && existing_id != new_id {
                Some(existing_id)
            } else {
                None
            };
            (new_id, old)
        }
        None => (client::create_proxy(cfg, &name, &proxy_url)?, None),
    };
    if proxy_id == 0 {
        return Err("代理条目没有拿到 id".to_string());
    }
    client::bind_account(cfg, &account, proxy_id)?;
    if let Some(old_id) = stale_id {
        let _ = client::delete_proxy(cfg, old_id);
    }
    Ok(json!({
        "proxyId": proxy_id,
        "proxyName": name,
        "accountId": account.get("id"),
        "proxyUrl": client::redact_url(&proxy_url),
    }))
}

/// isolation-unbind 的实际执行：解绑 keeper 账号并删除本插件建的那条代理（不删别人手建的）。
fn do_unbind(cfg: &Config) -> Result<Value, String> {
    let identity = cfg.isolation_identity.trim();
    if identity.is_empty() {
        return Err("还没有配置隔离身份".to_string());
    }
    let name = cfg.isolation_proxy_name();
    let pool = client::proxies(cfg)?;
    let found = pool
        .iter()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(name.as_str()))
        .and_then(|p| p.get("id"))
        .and_then(Value::as_i64);
    let account = client::keeper_account(cfg)?;
    let mut unbound = false;
    if account.get("found").and_then(Value::as_bool) == Some(true) {
        if let Some(proxy_id) = found {
            if account.get("proxyId").and_then(Value::as_i64) == Some(proxy_id) {
                client::bind_account(cfg, &account, 0)?;
                unbound = true;
            }
        }
    }
    let mut deleted = false;
    if let Some(proxy_id) = found {
        client::delete_proxy(cfg, proxy_id)?;
        deleted = true;
    }
    Ok(json!({
        "unbound": unbound,
        "proxyDeleted": deleted,
        "accountId": account.get("id"),
    }))
}

fn handle_action(shared: &Shared, ls: &mut LoopState, action: Action) -> bool {
    let cfg = shared.config();
    match action {
        Action::Start => {
            ls.held_stop = false;
            match server::start(shared, &cfg) {
                Ok(_) => log::info("已启动本地服务进程"),
                Err(e) => log::throttled("start-error", &format!("启动本地服务进程失败：{e}"), Duration::from_secs(60)),
            }
        }
        Action::Stop => {
            ls.held_stop = true;
            if server::terminate(shared) {
                log::info("已停止本地服务进程（保持停机，直到面板点启动）");
            }
        }
        Action::Restart => {
            ls.held_stop = false;
            match server::restart(shared, &cfg) {
                Ok(_) => log::info("已重启本地服务进程"),
                Err(e) => log::throttled("restart-error", &format!("重启本地服务进程失败：{e}"), Duration::from_secs(60)),
            }
        }
        Action::BindIsolation => {
            ls.last_isolation_action = match do_bind(&cfg) {
                Ok(detail) => {
                    ls.isolation_ensured_identity = cfg.isolation_identity.trim().to_string();
                    ls.last_isolation_ensure_at = Some(Instant::now());
                    log::info(&format!("隔离出口已绑定：{}（代理 URL {})", cfg.isolation_proxy_name(), detail.get("proxyUrl").and_then(Value::as_str).unwrap_or("")));
                    json!({ "action": "bind", "ok": true, "at": epoch_secs(), "detail": detail })
                }
                Err(e) => {
                    log::info(&format!("绑定隔离出口失败：{e}"));
                    json!({ "action": "bind", "ok": false, "at": epoch_secs(), "error": e })
                }
            };
        }
        Action::UnbindIsolation => {
            ls.isolation_ensured_identity.clear();
            ls.last_isolation_action = match do_unbind(&cfg) {
                Ok(detail) => {
                    log::info("隔离出口已解绑");
                    json!({ "action": "unbind", "ok": true, "at": epoch_secs(), "detail": detail })
                }
                Err(e) => {
                    log::info(&format!("解绑隔离出口失败：{e}"));
                    json!({ "action": "unbind", "ok": false, "at": epoch_secs(), "error": e })
                }
            };
        }
        Action::Shutdown => {
            if cfg.forward_enabled {
                // 退出（停用/卸载/重启换进程）时先把指向本插件端口的网关路由收掉：
                // 不收会残留一个指向已停端口的路由，之后该端口被别的进程占用时，
                // 网关会把带 Authorization 的请求送错地方。重启换进程时新进程
                // 首轮巡检会立即重新注册，窗口只是秒级。
                let route = peer::remove_route(&cfg);
                log::info(&format!(
                    "退出时注销网关转发路由：{}（removed={} skipped={}）",
                    cfg.forward_route,
                    route.get("removed").and_then(Value::as_bool).unwrap_or(false),
                    route.get("skipped").and_then(Value::as_bool).unwrap_or(false)
                ));
            }
            // 子进程归本插件所有：退出时一并停掉，换进程重启后新进程会重新拉起；
            // 若放任存活，它会占住端口和 DB 与新进程冲突。
            if server::terminate(shared) {
                log::info("退出时已停止本地服务进程");
            }
            shared.stopping.store(true, Ordering::SeqCst);
            log::info("收到退出动作：结束监督循环（本地服务进程已停）");
            return false;
        }
    }
    true
}

fn tick(shared: &Shared, ls: &mut LoopState) {
    ls.tick += 1;
    let cfg = shared.config();

    // 1) 本地服务进程状态与确保运行
    let mut server_error: Option<String> = None;
    let mut summary = server::summary(shared, &cfg);
    if cfg.enabled && !ls.held_stop && summary.get("running").and_then(Value::as_bool) != Some(true) {
        match server::ensure_running(shared, &cfg) {
            Ok(after) => summary = after,
            Err(e) => {
                log::throttled("ensure-error", &format!("拉起本地服务进程失败：{e}"), Duration::from_secs(60));
                server_error = Some(e);
                summary = server::summary(shared, &cfg);
            }
        }
    }
    let server_running = summary.get("running").and_then(Value::as_bool) == Some(true);

    // 2) 服务探活与账号/设置摘要（进程没跑时跳过，避免日志刷连接拒绝）
    let health = if server_running {
        client::models_health(&cfg)
    } else {
        json!({ "ok": false, "error": "本地服务进程未运行" })
    };
    let health_ok = health.get("ok").and_then(Value::as_bool) == Some(true);
    let account = if health_ok {
        match client::keeper_account(&cfg) {
            Ok(value) => value,
            Err(e) => json!({ "found": false, "error": e }),
        }
    } else {
        Value::Null
    };
    let runtime = if health_ok {
        match client::runtime_config(&cfg) {
            Ok(value) => value,
            Err(e) => json!({ "error": e }),
        }
    } else {
        Value::Null
    };

    // 3) peer 检查：keeper 登录态、无声明式依赖所以每次运行期核对
    let keeper = peer::keeper_status(&cfg);
    let present = peer::plugins_present(&cfg);
    let identity = cfg.isolation_identity.clone();
    let isolation_profile = if identity.is_empty() {
        Value::Null
    } else {
        peer::isolation_profile(&cfg, &identity)
    };
    let mut isolation_bound = false;
    let mut bound_proxy = Value::Null;
    if health_ok && !identity.is_empty() {
        if let (Some(bound_id), Ok(pool)) = (
            account.get("proxyId").and_then(Value::as_i64),
            client::proxies(&cfg),
        ) {
            if bound_id > 0 {
                if let Some(entry) = pool.iter().find(|p| p.get("id").and_then(Value::as_i64) == Some(bound_id)) {
                    bound_proxy = entry.clone();
                    isolation_bound = entry.get("name").and_then(Value::as_str) == Some(cfg.isolation_proxy_name().as_str());
                }
            }
        }
    }
    // 已绑定隔离出口时：进程首次巡检（如机器重启后）或代理被禁用/连续报错达冷却阈值时，自动重拉起出口并同步最新动态端口。
    if health_ok && !identity.is_empty() && isolation_bound {
        let proxy_fails = bound_proxy.get("failCount").and_then(Value::as_i64).unwrap_or(0);
        let proxy_enabled = bound_proxy.get("enabled").and_then(Value::as_bool).unwrap_or(true);
        let need_ensure = ls.isolation_ensured_identity != identity || !proxy_enabled || proxy_fails >= 3;
        let cooldown_ok = ls
            .last_isolation_ensure_at
            .map(|t| t.elapsed() >= Duration::from_secs(60))
            .unwrap_or(true);
        if need_ensure && cooldown_ok {
            ls.last_isolation_ensure_at = Some(Instant::now());
            match do_bind(&cfg) {
                Ok(detail) => {
                    ls.isolation_ensured_identity = identity.clone();
                    log::info(&format!(
                        "已对账隔离出口动态端口：{}（代理 URL {}）",
                        cfg.isolation_proxy_name(),
                        detail.get("proxyUrl").and_then(Value::as_str).unwrap_or("")
                    ));
                    if let Ok(pool) = client::proxies(&cfg) {
                        if let Some(entry) = pool.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(cfg.isolation_proxy_name().as_str())) {
                            bound_proxy = entry.clone();
                        }
                    }
                }
                Err(e) => {
                    log::throttled("isolation-ensure", &format!("对账隔离出口失败：{e}"), Duration::from_secs(120));
                }
            }
        }
    }

    // 3b) 转发通道：用最新配置对账网关路由（本轮开头的 cfg 快照可能已过期——
    // 用户刚点停用删掉路由时，旧快照会把它注册回来且无人再删）+ 监听/端到端探活。
    // 对账规则：启用且端口真在监听才注册；未启用/未监听只注销指向本插件端口的残留路由。
    let fcfg = shared.config();
    let route = peer::reconcile_route(&fcfg);
    let forward = peer::forward_health(&fcfg, &route);

    // 4) 告警（持续超过阈值才发；恢复发 resolved）
    let server_spawn_failed = server_error.is_some();
    evaluate_alert(
        shared,
        ls,
        "web2api-server-down",
        server_spawn_failed,
        60,
        "本地服务进程异常",
        &server_error.clone().unwrap_or_default(),
    );
    let service_down_body = if server_running {
        health.get("error").and_then(Value::as_str).unwrap_or("").to_string()
    } else {
        format!("服务进程未运行（二进制存在={}）", summary.get("exists").and_then(Value::as_bool).unwrap_or(false))
    };
    evaluate_alert(
        shared,
        ls,
        "web2api-down",
        !server_spawn_failed && (!server_running || !health_ok),
        60,
        "Web2API 不可用",
        &service_down_body,
    );
    let keeper_installed = present.get("keeperInstalled").and_then(Value::as_bool) == Some(true);
    let keeper_logged_in = keeper.get("ok").and_then(Value::as_bool) == Some(true)
        && keeper.get("loggedIn").and_then(Value::as_bool) == Some(true);
    let keeper_body = if !keeper_installed {
        format!("未安装 {} 插件：Cookie 供给中断，Web2API 登录态会随票据过期而失效", cfg.keeper_plugin_id)
    } else if !keeper_logged_in {
        format!("{} 显示未登录或不可用（请打开它的面板看登录状态）", cfg.keeper_plugin_id)
    } else {
        String::new()
    };
    evaluate_alert(
        shared,
        ls,
        "keeper-missing",
        !keeper_body.is_empty(),
        180,
        "Keeper 登录态异常",
        &keeper_body,
    );
    let isolation_body = if identity.is_empty() {
        String::new()
    } else if isolation_profile.get("found").and_then(Value::as_bool) != Some(true) {
        format!("浏览器隔离身份 {} 不存在（插件 {})", identity, cfg.isolation_plugin_id)
    } else {
        String::new()
    };
    evaluate_alert(
        shared,
        ls,
        "isolation-missing",
        !isolation_body.is_empty(),
        180,
        "隔离身份不存在",
        &isolation_body,
    );
    let forward_listen_bad = fcfg.forward_enabled
        && forward.get("listening").and_then(Value::as_bool) != Some(true);
    let forward_route_bad = fcfg.forward_enabled
        && (route.get("ok").and_then(Value::as_bool) != Some(true)
            || route.get("matches").and_then(Value::as_bool) != Some(true));
    let forward_body = if forward_listen_bad {
        format!("转发端口 127.0.0.1:{} 没有监听（端口被占或绑定失败，看监督者日志）", fcfg.forward_port)
    } else if forward_route_bad {
        let err = route.get("error").and_then(Value::as_str).unwrap_or("");
        if err.is_empty() {
            format!(
                "网关路由 {} 没有指向转发端口 {}（实际 {}）",
                fcfg.forward_route,
                fcfg.route_target(),
                route.get("target").and_then(Value::as_str).unwrap_or("未注册")
            )
        } else {
            format!("网关路由对账失败：{err}")
        }
    } else {
        String::new()
    };
    evaluate_alert(
        shared,
        ls,
        "web2api-forward-down",
        !forward_body.is_empty(),
        60,
        "转发通道异常",
        &forward_body,
    );

    // 5) 状态快照：落 status.json + 内存，面板 status 命令直接读（不含任何密钥）
    let mut active_alerts: Vec<String> = ls.alerted.iter().cloned().collect();
    active_alerts.sort();
    let snapshot = json!({
        "pid": std::process::id(),
        "running": server_running,
        "server": summary,
        "serverError": server_error,
        "health": health,
        "account": account,
        "runtimeConfig": runtime,
        "keeper": keeper,
        "pluginsPresent": present,
        "isolation": {
            "configured": !identity.is_empty(),
            "identity": identity,
            "profile": isolation_profile,
            "bound": isolation_bound,
            "boundProxy": bound_proxy,
            "proxyName": if identity.is_empty() { Value::Null } else { json!(cfg.isolation_proxy_name()) },
            "lastAction": ls.last_isolation_action,
        },
        "forward": forward,
        "heldStop": ls.held_stop,
        "tick": ls.tick,
        "alerts": active_alerts,
        "updatedAt": epoch_secs(),
    });
    shared.set_state(snapshot.clone());
    let path = shared.data_dir.join(STATUS_FILE);
    let tmp = shared.data_dir.join("status.json.tmp");
    if let Ok(text) = serde_json::to_string_pretty(&snapshot) {
        if let Err(e) = crate::config::atomic_write_private(&tmp, &path, text.as_bytes()) {
            log::throttled("status-write", &format!("写 status.json 失败：{e}"), Duration::from_secs(300));
        }
    }
}

pub fn run(shared: Arc<Shared>, rx: Receiver<Action>) {
    let cfg = shared.config();
    log::info(&format!(
        "监督循环启动（{}，服务 {}）",
        crate::VERSION,
        cfg.service_base_url()
    ));
    let mut ls = LoopState {
        held_stop: false,
        tick: 0,
        since: HashMap::new(),
        alerted: HashSet::new(),
        last_isolation_action: Value::Null,
        isolation_ensured_identity: String::new(),
        last_isolation_ensure_at: None,
    };
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        // 先处理排队的动作，再巡检一轮。
        let mut done = false;
        loop {
            match rx.try_recv() {
                Ok(action) => {
                    if !handle_action(&shared, &mut ls, action) {
                        done = true;
                        break;
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    done = true;
                    break;
                }
            }
        }
        if done || shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        tick(&shared, &mut ls);
        match rx.recv_timeout(Duration::from_secs(shared.config().poll_secs)) {
            Ok(action) => {
                if !handle_action(&shared, &mut ls, action) {
                    break;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // 收尾兜底：无论经 Shutdown 分支还是 stopping/通道断开直接退出，离开前都
    // 注销指向本插件端口的网关路由（已在 Shutdown 分支注销过则此时只是多一次只读核对）。
    {
        let cfg = shared.config();
        if cfg.forward_enabled {
            let route = peer::remove_route(&cfg);
            log::info(&format!(
                "退出收尾注销网关转发路由：{}（removed={} skipped={}）",
                cfg.forward_route,
                route.get("removed").and_then(Value::as_bool).unwrap_or(false),
                route.get("skipped").and_then(Value::as_bool).unwrap_or(false)
            ));
        }
    }
    if server::terminate(&shared) {
        log::info("退出收尾已停止本地服务进程");
    }
    log::info("监督循环退出");
}
