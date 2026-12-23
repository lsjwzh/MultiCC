//! Gemini 会话保活 —— MultiCC 插件（原 ~/gemini-web2api/session-keeper 的 Node 版迁成 Rust）。
//!
//! 拉起一个专用 Chrome，让它自己保持 Google 登录态；每隔几秒读一次浏览器「此刻」的 cookie，
//! 推给本机 gemini-web2api 的 `POST /admin/api/cookies/sync`。新版 Chrome 的 Google 登录是
//! 「设备绑定会话」，cookie 搬进 Web2API 就续不了，但浏览器自己会一直轮转 `__Secure-1PSIDTS`。
//!
//! 运行方式：
//!   gemini-session-keeper serve        常驻：MultiCC 拉起，标准输入输出逐行 JSON
//!   gemini-session-keeper run          前台跑保活循环（不接 MultiCC；调试、测试用，Ctrl-C 退出）
//!   gemini-session-keeper <command>    按次：从标准输入读一个 JSON，结果一行 JSON 写到标准输出
//!
//! 只连两处：本机 Web2API 和专用 Chrome 的调试管道（不开放任何端口）。
//! 日志和 status.json 里不写 cookie 值，也不写管理 token。

mod cdp;
mod commands;
mod config;
mod core;
mod keeper;
mod log;
mod serve;
mod sync;

use serde_json::{json, Value};
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub const PLUGIN_ID: &str = "gemini-session-keeper";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn foreground(data_dir: &std::path::Path) -> i32 {
    if let Err(e) = std::fs::create_dir_all(data_dir) {
        eprintln!("创建数据目录 {} 失败：{e}", data_dir.display());
        return 1;
    }
    log::init(data_dir);
    let shared = Arc::new(keeper::Shared::new(data_dir.to_path_buf(), config::Config::load(data_dir), None));
    let (tx, rx) = std::sync::mpsc::channel();
    *shared.tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    serve::install_signal_handlers();
    let watch = shared.clone();
    std::thread::spawn(move || loop {
        if serve::signalled() {
            watch.stopping.store(true, Ordering::SeqCst);
            watch.send(keeper::Action::Shutdown);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    keeper::run(shared, rx);
    0
}

fn main() {
    let command = std::env::args().nth(1).unwrap_or_default();
    let data_dir = config::default_data_dir();
    match command.as_str() {
        "serve" => std::process::exit(serve::run(&data_dir)),
        "run" => std::process::exit(foreground(&data_dir)),
        "--version" | "version" => {
            println!("{PLUGIN_ID} {VERSION}");
            return;
        }
        _ => {}
    }
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    let input: Value = if raw.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(e) => {
                println!("{}", json!({ "ok": false, "error": format!("输入不是 JSON：{e}") }));
                std::process::exit(2);
            }
        }
    };
    let ctx = commands::Ctx { data_dir, shared: None };
    match commands::run(&ctx, &command, &input) {
        Ok(data) => println!("{}", json!({ "ok": true, "data": data })),
        Err(e) => {
            println!("{}", json!({ "ok": false, "error": e }));
            std::process::exit(1);
        }
    }
}
