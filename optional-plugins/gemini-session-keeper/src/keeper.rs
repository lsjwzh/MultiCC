//! 保活主循环（原 keeper.mjs）：拉起专用 Chrome，每隔 pollSecs 读一次 cookie，推给 Web2API。
//!
//! 常驻时它在单独线程里跑；面板命令经 `Control` 投递动作（立即同步、亮出登录窗、最小化、
//! 刷新会话页、重启浏览器、停/启），由这条线程在两轮之间执行，CDP 连接只有它一个人用。
//! 状态（不含 cookie 值和 token）写到数据目录的 status.json，并在 `Shared` 里留一份给面板。

use crate::cdp::ChromeSession;
use crate::config::Config;
use crate::core::{
    is_session_url, login_state, pick_sync_cookies, push_reason, watched_fingerprint, SyncCookie,
    PSIDTS,
};
use crate::log;
use crate::sync;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MIN: Duration = Duration::from_secs(60);
pub const STATUS_FILE: &str = "status.json";
/// 这么久一直没登录，或者推送一直失败，就报警（短暂的掉线不打扰人）。
const ALERT_AFTER_MS: i64 = 3 * 60 * 1000;
pub const ALERT_LOGIN: &str = "gemini-login-expired";
pub const ALERT_SYNC: &str = "gemini-sync-failing";
pub const ALERT_CHROME: &str = "gemini-chrome-down";

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn iso(ms: i64) -> Value {
    if ms <= 0 {
        return Value::Null;
    }
    let secs = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::gmtime_r(&secs, &mut tm) };
    json!(format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        ms % 1000
    ))
}

/// 面板能投递给保活线程的动作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    SyncNow,
    OpenLogin,
    Minimize,
    Reload,
    /// 配置改了浏览器相关项，或用户点了「重启浏览器」。
    Restart,
    /// 停掉浏览器、暂停同步（enabled=false）。
    Pause,
    /// 恢复（enabled=true）。
    Resume,
    /// 进程要退出：关浏览器后结束循环。
    Shutdown,
}

#[derive(Debug, Clone, Default)]
pub struct LastPush {
    pub at: i64,
    pub reason: String,
    pub action: String,
    pub id: Option<i64>,
}

/// 一轮的状态，面板读它。不含 cookie 值。
#[derive(Debug, Clone, Default)]
pub struct State {
    pub running: bool,
    pub paused: bool,
    pub started_at: i64,
    pub chrome_pid: u32,
    pub chrome_version: String,
    pub logged_in: bool,
    pub missing_osid: bool,
    pub cookie_count: usize,
    pub psidts_changed_at: i64,
    pub last_rotation_gap_ms: i64,
    pub last_reload_at: i64,
    pub last_push: Option<LastPush>,
    pub last_error: String,
    pub window_state: String,
    pub logged_out_since: i64,
    pub failing_since: i64,
    pub updated_at: i64,
    /// 浏览器起不来的原因（资料目录被占用、Chrome 找不到……）。
    pub launch_error: String,
    pub launch_failing_since: i64,
}

impl State {
    pub fn to_json(&self, cfg: &Config, profile_dir: &Path) -> Value {
        json!({
            "running": self.running,
            "paused": self.paused,
            "started_at": iso(self.started_at),
            "pid": std::process::id(),
            "chrome_pid": self.chrome_pid,
            "chrome_version": self.chrome_version,
            "profile_dir": profile_dir.to_string_lossy(),
            "target_url": cfg.target_url,
            "server": cfg.normalized_server(),
            "label": cfg.label,
            "logged_in": self.logged_in,
            "missing_osid": self.missing_osid,
            "cookie_count": self.cookie_count,
            "psidts_changed_at": iso(self.psidts_changed_at),
            "last_rotation_gap_secs": if self.last_rotation_gap_ms > 0 { json!(self.last_rotation_gap_ms / 1000) } else { Value::Null },
            "last_reload_at": iso(self.last_reload_at),
            "last_push": self.last_push.as_ref().map(|p| json!({
                "at": iso(p.at), "reason": p.reason, "action": p.action, "id": p.id,
            })),
            "last_error": self.last_error,
            "launch_error": self.launch_error,
            "window_state": self.window_state,
            "updated_at": iso(self.updated_at),
        })
    }
}

/// 保活线程和面板命令共用的东西。
pub struct Shared {
    pub data_dir: PathBuf,
    pub config: Mutex<Config>,
    pub state: Mutex<State>,
    pub tx: Mutex<Option<Sender<Action>>>,
    /// 发给 MultiCC 的事件（alert）；按次运行时为 None。
    pub events: Option<Box<dyn Fn(Value) + Send + Sync>>,
    alerts: Mutex<std::collections::HashSet<String>>,
    pub stopping: AtomicBool,
}

impl Shared {
    pub fn new(data_dir: PathBuf, config: Config, events: Option<Box<dyn Fn(Value) + Send + Sync>>) -> Self {
        Self {
            data_dir,
            config: Mutex::new(config),
            state: Mutex::new(State::default()),
            tx: Mutex::new(None),
            events,
            alerts: Mutex::new(Default::default()),
            stopping: AtomicBool::new(false),
        }
    }

    pub fn config(&self) -> Config {
        self.config.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        let mut st = self.state.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut st);
        st.updated_at = now_ms();
    }

    pub fn send(&self, action: Action) -> bool {
        match self.tx.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            Some(tx) => tx.send(action).is_ok(),
            None => false,
        }
    }

    fn alert(&self, key: &str, level: &str, title: &str, body: &str) {
        let fresh = self.alerts.lock().unwrap_or_else(|p| p.into_inner()).insert(key.to_string());
        if fresh {
            if let Some(emit) = &self.events {
                emit(json!({ "event": "alert", "key": key, "level": level, "title": title, "body": body }));
            }
        }
    }

    fn resolve(&self, key: &str) {
        let had = self.alerts.lock().unwrap_or_else(|p| p.into_inner()).remove(key);
        if had {
            if let Some(emit) = &self.events {
                emit(json!({ "event": "alert", "key": key, "resolved": true }));
            }
        }
    }

    /// 还没恢复的告警 key（面板显示用）。
    pub fn active_alerts(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.alerts.lock().unwrap_or_else(|p| p.into_inner()).iter().cloned().collect();
        keys.sort();
        keys
    }

    pub fn write_status(&self) {
        let cfg = self.config();
        let profile = cfg.effective_profile_dir(&self.data_dir);
        let body = serde_json::to_string_pretty(&self.state().to_json(&cfg, &profile)).unwrap_or_default() + "\n";
        let dest = self.data_dir.join(STATUS_FILE);
        let tmp = self.data_dir.join("status.json.tmp");
        if let Err(e) = crate::config::atomic_write_private(&tmp, &dest, body.as_bytes()) {
            log::throttled("status", &format!("写 status.json 失败：{e}"), 5 * MIN);
        }
    }
}

/// 一次浏览器会话里要记住的东西（换浏览器就清零）。
struct Session {
    chrome: ChromeSession,
    psidts: Option<String>,
    last_pushed_fp: String,
    last_push_at: i64,
    brought_up: bool,
    sync_now: bool,
}

fn body_hint(key: &str) -> &'static str {
    match key {
        ALERT_LOGIN => "在保活浏览器窗口里重新登录 Google（MultiCC「资料与插件 → 插件 → Gemini 会话保活」可以把窗口叫出来）。",
        ALERT_SYNC => "检查 Web2API 是否在运行、地址和管理 token 是否正确（插件面板里能看到最近的错误）。",
        _ => "在 MultiCC「资料与插件 → 插件 → Gemini 会话保活」查看原因。",
    }
}

fn find_or_open_page(chrome: &mut ChromeSession, cfg: &Config) -> Result<String, String> {
    let targets = chrome.call("Target.getTargets", json!({}), None, Duration::from_secs(10))?;
    let page = targets
        .get("targetInfos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|t| {
            t.get("type").and_then(Value::as_str) == Some("page")
                && is_session_url(t.get("url").and_then(Value::as_str).unwrap_or(""), &cfg.target_url)
        })
        .and_then(|t| t.get("targetId").and_then(Value::as_str))
        .map(str::to_string);
    if let Some(id) = page {
        return Ok(id);
    }
    let made = chrome.call(
        "Target.createTarget",
        json!({ "url": cfg.target_url, "background": true }),
        None,
        Duration::from_secs(10),
    )?;
    log::info(&format!("没有打开着的会话页，新开了一个：{}", cfg.target_url));
    std::thread::sleep(Duration::from_millis(1500));
    made.get("targetId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "Target.createTarget 没返回 targetId".to_string())
}

fn read_cookies(chrome: &mut ChromeSession, cfg: &Config) -> Result<Vec<SyncCookie>, String> {
    let res = chrome.call("Storage.getCookies", json!({}), None, Duration::from_secs(10))?;
    let all = res.get("cookies").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(pick_sync_cookies(&all, &cfg.effective_cookie_host()))
}

/// 一轮：会话页 → cookie → 登录态 → 票据 → 推送 → 窗口 → 超期刷新。
fn tick(shared: &Shared, sess: &mut Session, cfg: &Config) -> Result<(), String> {
    let now = now_ms();
    let page = find_or_open_page(&mut sess.chrome, cfg)?;
    let picked = read_cookies(&mut sess.chrome, cfg)?;
    let login = login_state(&picked);
    let prev = shared.state();

    if login.logged_in != prev.logged_in {
        log::info(if login.logged_in {
            "浏览器里已有 Google 登录态"
        } else {
            "浏览器里的 Google 登录态没了，要在专用浏览器里重新登录"
        });
        sess.brought_up = false;
    }
    if login.missing_osid && login.logged_in && !prev.missing_osid {
        log::throttled("osid", "缺 OSID：会话页完整加载过一次 gemini.google.com 才会有", MIN);
    }

    // 票据轮转：判断「浏览器还在不在自己续命」的依据。
    let ticket = picked.iter().find(|c| c.name == PSIDTS).map(|c| c.value.clone());
    let mut changed_at = prev.psidts_changed_at;
    let mut gap = prev.last_rotation_gap_ms;
    if ticket != sess.psidts {
        if ticket.is_some() && sess.psidts.is_some() && changed_at > 0 {
            gap = now - changed_at;
            log::info(&format!("票据轮转：{PSIDTS} 换了新值（距上次 {}）", log::ago(gap)));
        }
        changed_at = if ticket.is_some() { now } else { 0 };
        sess.psidts = ticket;
    }

    // 推送。
    let fp = watched_fingerprint(&picked);
    let mut reason = push_reason(
        login.logged_in,
        fp != sess.last_pushed_fp,
        sess.last_push_at,
        now,
        cfg.min_push_secs * 1000,
        cfg.heartbeat_secs * 1000,
    )
    .map(str::to_string);
    if reason.is_none() && sess.sync_now && login.logged_in {
        reason = Some("manual".into());
    }
    sess.sync_now = false;
    let mut pushed = None;
    let mut error = prev.last_error.clone();
    let mut failing_since = prev.failing_since;
    if let Some(reason) = reason {
        match sync::push(cfg, &picked) {
            Ok(reply) => {
                sess.last_push_at = now_ms();
                sess.last_pushed_fp = fp;
                error.clear();
                failing_since = 0;
                if reply.action != "unchanged" {
                    let what = if reply.message.is_empty() { &reply.action } else { &reply.message };
                    log::info(&format!("已同步到 Web2API（{reason}）：{what}"));
                }
                pushed = Some(LastPush { at: sess.last_push_at, reason, action: reply.action, id: reply.id });
            }
            Err(e) => {
                log::throttled("push", &format!("同步到 Web2API 失败：{e}"), 5 * MIN);
                error = e;
                if failing_since == 0 {
                    failing_since = now;
                }
            }
        }
    }

    // 窗口：没登录就把会话页亮出来让人登录；同步成功后最小化，不挡桌面。
    let mut window = prev.window_state.clone();
    if !cfg.headless {
        let had_push = pushed.is_some() || prev.last_push.is_some();
        let res = if !login.logged_in {
            if !sess.brought_up {
                sess.brought_up = true;
                sess.chrome.bring_up(&page).map(|w| {
                    log::info(&format!("已把登录页切到前面（窗口 {w}）"));
                    w
                })
            } else {
                Ok(window.clone())
            }
        } else if had_push && cfg.minimize && window != "minimized" {
            sess.chrome.minimize(&page).map(|w| {
                if w == "minimized" {
                    log::info("保活浏览器窗口已最小化");
                } else {
                    log::throttled("minimize", &format!("窗口暂时最小化不了（当前 {w}），下一轮再试"), MIN);
                }
                w
            })
        } else {
            Ok(window.clone())
        };
        match res {
            Ok(w) => window = w,
            Err(e) => log::throttled("window", &format!("调整窗口失败：{e}"), 5 * MIN),
        }
    }

    // 保活：票据太久没轮转，刷新会话页让它重新走一遍。
    let stale_ms = (cfg.stale_secs * 1000) as i64;
    let mut reloaded = prev.last_reload_at;
    if login.logged_in && changed_at > 0 && now - changed_at > stale_ms && now - reloaded > stale_ms / 3 {
        log::info(&format!("票据已经 {} 没轮转，刷新会话页", log::ago(now - changed_at)));
        sess.chrome.with_page(&page, |c, sid| c.call("Page.reload", json!({}), Some(sid), Duration::from_secs(10)))?;
        reloaded = now_ms();
    }

    let logged_out_since = if login.logged_in { 0 } else if prev.logged_out_since > 0 { prev.logged_out_since } else { now };
    shared.update(|st| {
        st.logged_in = login.logged_in;
        st.missing_osid = login.missing_osid;
        st.cookie_count = picked.len();
        st.psidts_changed_at = changed_at;
        st.last_rotation_gap_ms = gap;
        if pushed.is_some() {
            st.last_push = pushed;
        }
        st.last_error = error;
        st.failing_since = failing_since;
        st.window_state = window;
        st.last_reload_at = reloaded;
        st.logged_out_since = logged_out_since;
    });
    raise_alerts(shared, now);
    Ok(())
}

fn raise_alerts(shared: &Shared, now: i64) {
    let st = shared.state();
    if st.logged_out_since > 0 && now - st.logged_out_since >= ALERT_AFTER_MS {
        shared.alert(ALERT_LOGIN, "warn", "Gemini 登录态失效", body_hint(ALERT_LOGIN));
    } else if st.logged_in {
        shared.resolve(ALERT_LOGIN);
    }
    if st.failing_since > 0 && now - st.failing_since >= ALERT_AFTER_MS {
        let body = format!("最近的错误：{}。{}", st.last_error, body_hint(ALERT_SYNC));
        shared.alert(ALERT_SYNC, "warn", "Gemini Cookie 同步失败", &body);
    } else if st.failing_since == 0 {
        shared.resolve(ALERT_SYNC);
    }
}

/// 两轮之间等 poll，期间有动作就提前返回。
fn wait(rx: &Receiver<Action>, poll: Duration) -> Option<Action> {
    match rx.recv_timeout(poll) {
        Ok(a) => Some(a),
        Err(RecvTimeoutError::Timeout) => None,
        Err(RecvTimeoutError::Disconnected) => Some(Action::Shutdown),
    }
}

fn launch(shared: &Shared, cfg: &Config) -> Result<Session, String> {
    let profile = cfg.effective_profile_dir(&shared.data_dir);
    log::info(&format!("启动 Chrome（资料目录 {}）", profile.display()));
    let mut chrome = ChromeSession::launch(cfg, &profile)?;
    let version = chrome.wait_ready(Duration::from_secs(30))?;
    log::info(&format!(
        "Chrome {version} 已连上（pid {}{}）",
        chrome.pid(),
        if cfg.headless { "，无头" } else { "" }
    ));
    let pid = chrome.pid();
    shared.update(|st| {
        st.running = true;
        st.paused = false;
        st.started_at = now_ms();
        st.chrome_pid = pid;
        st.chrome_version = version;
        st.launch_error.clear();
        st.launch_failing_since = 0;
        st.window_state.clear();
    });
    shared.resolve(ALERT_CHROME);
    Ok(Session { chrome, psidts: None, last_pushed_fp: String::new(), last_push_at: 0, brought_up: false, sync_now: false })
}

fn mark_stopped(shared: &Shared, paused: bool) {
    shared.update(|st| {
        st.running = false;
        st.paused = paused;
        st.chrome_pid = 0;
        st.window_state.clear();
        if paused {
            // 用户自己停的：登录、同步的计时都不算，免得恢复后马上报警。
            st.logged_out_since = 0;
            st.failing_since = 0;
            st.launch_failing_since = 0;
            st.launch_error.clear();
        }
    });
    if paused {
        for key in [ALERT_LOGIN, ALERT_SYNC, ALERT_CHROME] {
            shared.resolve(key);
        }
    }
    shared.write_status();
}

/// 面板动作里要直接动浏览器的那几个。
fn apply(sess: &mut Session, cfg: &Config, action: &Action) -> Result<(), String> {
    match action {
        Action::SyncNow => {
            sess.sync_now = true;
            Ok(())
        }
        Action::OpenLogin | Action::Minimize | Action::Reload => {
            let page = find_or_open_page(&mut sess.chrome, cfg)?;
            match action {
                Action::OpenLogin => sess.chrome.bring_up(&page).map(|w| log::info(&format!("按面板要求把会话页切到前面（窗口 {w}）"))),
                Action::Minimize => sess.chrome.minimize(&page).map(|_| ()),
                _ => sess
                    .chrome
                    .with_page(&page, |c, sid| c.call("Page.reload", json!({}), Some(sid), Duration::from_secs(10)))
                    .map(|_| log::info("按面板要求刷新了会话页")),
            }
        }
        _ => Ok(()),
    }
}

/// 保活主循环，直到收到 Shutdown。浏览器意外退出或起不来时按 failurePauseSecs 退避再拉起。
pub fn run(shared: Arc<Shared>, rx: Receiver<Action>) {
    let mut session: Option<Session> = None;
    let mut backoff_until = 0i64;
    loop {
        if shared.stopping.load(Ordering::SeqCst) {
            break;
        }
        let cfg = shared.config();
        if !cfg.enabled {
            if let Some(mut s) = session.take() {
                log::info("同步已暂停：关掉保活浏览器");
                s.chrome.close_gracefully();
            }
            mark_stopped(&shared, true);
            match wait(&rx, Duration::from_secs(3600)) {
                Some(Action::Shutdown) => break,
                _ => continue,
            }
        }
        if session.is_none() {
            if now_ms() < backoff_until {
                let left = Duration::from_millis((backoff_until - now_ms()).max(0) as u64);
                match wait(&rx, left.min(Duration::from_secs(5))) {
                    Some(Action::Shutdown) => break,
                    Some(Action::Restart) => backoff_until = 0,
                    _ => {}
                }
                continue;
            }
            match launch(&shared, &cfg) {
                Ok(s) => session = Some(s),
                Err(e) => {
                    log::throttled("launch", &format!("启动保活浏览器失败：{e}"), 5 * MIN);
                    let now = now_ms();
                    shared.update(|st| {
                        st.running = false;
                        st.launch_error = e.clone();
                        if st.launch_failing_since == 0 {
                            st.launch_failing_since = now;
                        }
                    });
                    if now - shared.state().launch_failing_since >= ALERT_AFTER_MS {
                        let body = format!("{e}。{}", body_hint(ALERT_CHROME));
                        shared.alert(ALERT_CHROME, "warn", "Gemini 保活浏览器起不来", &body);
                    }
                    shared.write_status();
                    backoff_until = now_ms() + (cfg.failure_pause_secs.max(5) * 1000) as i64;
                    continue;
                }
            }
        }

        let sess = session.as_mut().expect("session");
        if let Err(e) = tick(&shared, sess, &cfg) {
            if sess.chrome.is_closed() || sess.chrome.try_exit_status().is_some() {
                log::info("Chrome 意外退出，稍后重新拉起");
                let quick = now_ms() - shared.state().started_at < 30_000;
                session = None;
                mark_stopped(&shared, false);
                backoff_until = now_ms() + if quick { (cfg.failure_pause_secs * 1000) as i64 } else { 2_000 };
                continue;
            }
            log::throttled("tick", &format!("这一轮出错：{e}"), 5 * MIN);
        }
        shared.write_status();

        let mut next = wait(&rx, Duration::from_secs(cfg.poll_secs));
        while let Some(action) = next.take() {
            match action {
                Action::Shutdown => {
                    if let Some(mut s) = session.take() {
                        s.chrome.close_gracefully();
                    }
                    mark_stopped(&shared, false);
                    return;
                }
                Action::Pause => {
                    let mut c = shared.config.lock().unwrap_or_else(|p| p.into_inner());
                    c.enabled = false;
                }
                Action::Resume => {
                    let mut c = shared.config.lock().unwrap_or_else(|p| p.into_inner());
                    c.enabled = true;
                }
                Action::Restart => {
                    if let Some(mut s) = session.take() {
                        log::info("重启保活浏览器");
                        s.chrome.close_gracefully();
                    }
                    mark_stopped(&shared, false);
                    backoff_until = 0;
                }
                other => {
                    if let Some(s) = session.as_mut() {
                        if let Err(e) = apply(s, &cfg, &other) {
                            log::throttled("action", &format!("面板操作失败：{e}"), MIN);
                        }
                    }
                    // 立即同步：马上跑下一轮，不等 poll。
                    if other == Action::SyncNow {
                        break;
                    }
                }
            }
            next = rx.try_recv().ok();
        }
    }
    if let Some(mut s) = session.take() {
        s.chrome.close_gracefully();
    }
    mark_stopped(&shared, false);
}
