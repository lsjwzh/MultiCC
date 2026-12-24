//! 监督循环：周期性确保容器在跑、探活 Web2API、核对 keeper 账号与 peer 登录态，
//! 写 status.json 供面板读，并按持续时长发 alert / resolved 事件。
//!
//! 启停语义：容器是独立 Docker 容器，本进程退出不连带停它；
//! 面板 stop 把循环置为 held（保持停机不再被拉起），start 才解除。
//! 隔离出口绑定只在 isolation-bind 命令触发时发生（分配出口、建代理条目、绑账号），巡检不自动改绑定。

use crate::client;
use crate::config::Config;
use crate::docker;
use crate::log;
use crate::peer;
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
    let container_url = egress
        .get("containerProxyUrl")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if container_url.is_empty() {
        return Err("egress 没有返回容器内代理地址".to_string());
    }
    let name = cfg.isolation_proxy_name();
    let pool = client::proxies(cfg)?;
    let proxy_id = match pool.iter().find(|p| p.get("name").and_then(Value::as_str) == Some(name.as_str())) {
        Some(existing) => existing.get("id").and_then(Value::as_i64).unwrap_or(0),
        None => client::create_proxy(cfg, &name, &container_url)?,
    };
    if proxy_id == 0 {
        return Err("代理条目没有拿到 id".to_string());
    }
    let account = client::keeper_account(cfg)?;
    if account.get("found").and_then(Value::as_bool) != Some(true) {
        return Err(format!(
            "Web2API 里还没有标签为 {} 的账号记录，先等 keeper 向本服务同步一次 Cookie",
            cfg.keeper_label
        ));
    }
    client::bind_account(cfg, &account, proxy_id)?;
    Ok(json!({
        "proxyId": proxy_id,
        "proxyName": name,
        "accountId": account.get("id"),
        "containerProxyUrl": client::redact_url(&container_url),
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
            match docker::start(&cfg) {
                Ok(_) => log::info(&format!("已启动容器 {}", cfg.container_name)),
                Err(e) => log::throttled("start-error", &format!("启动容器失败：{e}"), Duration::from_secs(60)),
            }
        }
        Action::Stop => {
            ls.held_stop = true;
            match docker::stop(&cfg) {
                Ok(_) => log::info(&format!("已停止容器 {}（保持停机，直到面板点启动）", cfg.container_name)),
                Err(e) => log::throttled("stop-error", &format!("停止容器失败：{e}"), Duration::from_secs(60)),
            }
        }
        Action::Restart => {
            ls.held_stop = false;
            match docker::restart(&cfg) {
                Ok(_) => log::info(&format!("已重启容器 {}", cfg.container_name)),
                Err(e) => log::throttled("restart-error", &format!("重启容器失败：{e}"), Duration::from_secs(60)),
            }
        }
        Action::BindIsolation => {
            ls.last_isolation_action = match do_bind(&cfg) {
                Ok(detail) => {
                    log::info(&format!("隔离出口已绑定：{}（代理 URL {})", cfg.isolation_proxy_name(), detail.get("containerProxyUrl").and_then(Value::as_str).unwrap_or("")));
                    json!({ "action": "bind", "ok": true, "at": epoch_secs(), "detail": detail })
                }
                Err(e) => {
                    log::info(&format!("绑定隔离出口失败：{e}"));
                    json!({ "action": "bind", "ok": false, "at": epoch_secs(), "error": e })
                }
            };
        }
        Action::UnbindIsolation => {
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
            shared.stopping.store(true, Ordering::SeqCst);
            log::info("收到退出动作：结束监督循环（容器保持现状）");
            return false;
        }
    }
    true
}

fn tick(shared: &Shared, ls: &mut LoopState) {
    ls.tick += 1;
    let cfg = shared.config();

    // 1) 容器状态与确保运行
    let mut docker_error: Option<String> = None;
    let mut summary = json!({ "exists": false, "running": false });
    match docker::inspect_summary(&cfg) {
        Ok(Some(found)) => {
            summary = found;
            let running = summary.get("running").and_then(Value::as_bool) == Some(true);
            if cfg.enabled && !ls.held_stop && !running {
                log::throttled(
                    "ensure",
                    &format!("容器 {} 未运行，正在拉起", cfg.container_name),
                    Duration::from_secs(120),
                );
                match docker::ensure_running(&cfg) {
                    Ok(after) => summary = after,
                    Err(e) => {
                        log::throttled("ensure-error", &format!("拉起容器失败：{e}"), Duration::from_secs(60));
                        docker_error = Some(e);
                    }
                }
            }
        }
        Ok(None) => {
            if cfg.enabled && !ls.held_stop {
                match docker::ensure_running(&cfg) {
                    Ok(after) => {
                        summary = after;
                        log::info(&format!("已按规格新建并启动容器 {}", cfg.container_name));
                    }
                    Err(e) => {
                        docker_error = Some(e);
                    }
                }
            }
        }
        Err(e) => docker_error = Some(e),
    }
    let container_running = summary.get("running").and_then(Value::as_bool) == Some(true);

    // 2) 服务探活与账号/设置摘要（容器没跑时跳过，避免日志刷连接拒绝）
    let health = if container_running {
        client::models_health(&cfg)
    } else {
        json!({ "ok": false, "error": "容器未运行" })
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

    // 3b) 转发通道：用最新配置对账网关路由（本轮开头的 cfg 快照可能已过期——
    // 用户刚点停用删掉路由时，旧快照会把它注册回来且无人再删）+ 监听/端到端探活。
    // 对账规则：启用且端口真在监听才注册；未启用/未监听只注销指向本插件端口的残留路由。
    let fcfg = shared.config();
    let route = peer::reconcile_route(&fcfg);
    let forward = peer::forward_health(&fcfg, &route);

    // 4) 告警（持续超过阈值才发；恢复发 resolved）
    let docker_down = docker_error.is_some();
    evaluate_alert(
        shared,
        ls,
        "web2api-docker-down",
        docker_down,
        60,
        "Docker 不可用",
        &docker_error.clone().unwrap_or_default(),
    );
    let service_down_body = if container_running {
        health.get("error").and_then(Value::as_str).unwrap_or("").to_string()
    } else {
        format!("容器状态：{}", summary.get("status").and_then(Value::as_str).unwrap_or("不存在"))
    };
    evaluate_alert(
        shared,
        ls,
        "web2api-down",
        !docker_down && (!container_running || !health_ok),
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
        "running": container_running,
        "container": summary,
        "dockerError": docker_error,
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
        "监督循环启动（{}，容器 {}，服务 {}）",
        crate::VERSION,
        cfg.container_name,
        cfg.service_base_url()
    ));
    let mut ls = LoopState {
        held_stop: false,
        tick: 0,
        since: HashMap::new(),
        alerted: HashSet::new(),
        last_isolation_action: Value::Null,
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
    log::info("监督循环退出");
}
