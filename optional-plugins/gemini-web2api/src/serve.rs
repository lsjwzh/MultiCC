//! 常驻模式：MultiCC 拉起 `gemini-web2api-plugin serve`，标准输入输出逐行 JSON
//! （协议见 MultiCC 仓库 plugins/README.md「常驻插件与通知渠道」）。
//!
//! - 同一个数据目录只允许一个常驻进程（flock）：MultiCC 平滑重启时新旧两份可能短暂并存，
//!   新的等旧的退出，最多等 15 秒，等不到就退出码 75，由 MultiCC 退避重启。
//! - 拿到锁后发 hello，然后在单独线程里跑监督循环（本地服务进程托管与周期巡检）。
//! - 标准输入读到结束（MultiCC 退出、重启或停掉插件）：监督循环退出，本地服务子进程一并停掉（换进程重启后新进程重新拉起）。
//! - SIGTERM / SIGINT 同样结束监督循环。

use crate::commands::{self, Ctx};
use crate::config::Config;
use crate::log;
use crate::supervisor::{self, Action, Shared};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PROTOCOL: u32 = 1;

static STDOUT: Mutex<()> = Mutex::new(());
static SIGNALLED: AtomicBool = AtomicBool::new(false);

fn write_line(value: &Value) {
    let _guard = STDOUT.lock().unwrap_or_else(|p| p.into_inner());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn acquire_single_instance(data_dir: &Path) -> Result<std::fs::File, String> {
    use std::os::unix::io::AsRawFd;
    let path = data_dir.join("serve.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("打不开 {}：{e}", path.display()))?;
    for _ in 0..150 {
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("另一个常驻进程还在运行（15 秒内没有退出）".into())
}

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

pub fn signalled() -> bool {
    SIGNALLED.load(Ordering::SeqCst)
}

pub fn install_signal_handlers() {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
        // MultiCC 那头关掉管道时别被 SIGPIPE 直接打死，让写失败走正常的退出路径。
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
}

fn handle(ctx: &Ctx, message: &Value) -> Result<Value, String> {
    match message.get("type").and_then(Value::as_str).unwrap_or_default() {
        "run" => {
            let command = message.get("command").and_then(Value::as_str).unwrap_or_default();
            let input = message.get("input").cloned().unwrap_or_else(|| json!({}));
            commands::run(ctx, command, &input)
        }
        "status" => {
            let snap = ctx.shared.as_ref().map(|s| s.state()).unwrap_or_default();
            Ok(json!({
                "ready": true,
                "running": snap.get("running").and_then(Value::as_bool).unwrap_or(false),
                "paused": snap.get("heldStop").and_then(Value::as_bool).unwrap_or(false),
            }))
        }
        other => Err(format!("不认识的消息类型：{other}")),
    }
}

pub fn run(data_dir: &Path) -> i32 {
    if let Err(e) = std::fs::create_dir_all(data_dir) {
        eprintln!("创建数据目录 {} 失败：{e}", data_dir.display());
        return 1;
    }
    let _instance = match acquire_single_instance(data_dir) {
        Ok(file) => file,
        Err(e) => {
            eprintln!("{e}");
            return 75;
        }
    };
    log::init(data_dir);
    install_signal_handlers();

    let cfg = Config::load(data_dir);
    let shared = Arc::new(Shared::new(
        data_dir.to_path_buf(),
        cfg,
        Some(Box::new(|event| write_line(&event))),
    ));
    let (tx, rx) = channel::<Action>();
    shared.attach(tx);

    write_line(&json!({ "event": "hello", "protocol": PROTOCOL, "version": crate::VERSION }));
    log::info(&format!("常驻进程启动（{}，数据目录 {}）", crate::VERSION, data_dir.display()));

    let sup_shared = shared.clone();
    let supervisor_thread = std::thread::spawn(move || supervisor::run(sup_shared, rx));

    // 转发线程：按当前配置维持 127.0.0.1:<forwardPort> 监听，把请求转发到 Web2API。
    let proxy_shared = shared.clone();
    std::thread::spawn(move || crate::proxy::run(proxy_shared));

    // 信号看门狗：收到 SIGTERM/SIGINT 就让监督循环收尾。
    let watch_shared = shared.clone();
    std::thread::spawn(move || loop {
        if SIGNALLED.load(Ordering::SeqCst) {
            log::info("收到退出信号：结束监督循环后退出（本地服务进程一并停掉）");
            // 先投递 Shutdown 再置 stopping：顺序反了时监督循环可能先看到
            // stopping=true 在循环顶部直接退出、还没排空队列，Shutdown 分支
            // 里的路由注销被跳过（supervisor::run 收尾还会再兜底注销一次）。
            watch_shared.send(Action::Shutdown);
            watch_shared.stopping.store(true, Ordering::SeqCst);
            return;
        }
        std::thread::sleep(Duration::from_millis(200));
    });

    // 标准输入读在单独线程里：主线程等监督线程结束，这样信号和 stdin EOF 都走同一条收尾路径。
    let ctx = Arc::new(Ctx { data_dir: data_dir.to_path_buf(), shared: Some(shared.clone()) });
    let stdin_shared = shared.clone();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = match serde_json::from_str(&line) {
                Ok(m) => m,
                Err(_) => {
                    eprintln!("ignored a line that is not JSON");
                    continue;
                }
            };
            let reply = handle(&ctx, &message);
            if let Some(id) = message.get("id").filter(|id| id.is_i64() || id.is_u64()) {
                write_line(&match reply {
                    Ok(data) => json!({ "id": id, "ok": true, "data": data }),
                    Err(error) => json!({ "id": id, "ok": false, "error": error }),
                });
            }
        }
        log::info("标准输入已结束：结束监督循环后退出（本地服务进程一并停掉）");
        stdin_shared.send(Action::Shutdown);
        stdin_shared.stopping.store(true, Ordering::SeqCst);
    });

    let _ = supervisor_thread.join();
    log::info("常驻进程退出");
    0
}
