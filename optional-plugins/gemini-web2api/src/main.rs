//! Gemini Web2API —— MultiCC 插件（监督者）。
//!
//! 托管本机 gemini-web2api 服务：它本体是容器里的 Linux 二进制（没有本机原生构建），
//! 所以本插件按 compose 的既有规格接管 Docker 容器（同名容器、同数据卷、同一份 .env），
//! 负责启停、周期探活与状态汇总。登录 Cookie 不归这里管：由 gemini-session-keeper 插件
//! 的 Chrome 供给并直推 Web2API；本插件只做运行期检查（账号在不在、健康吗、绑没绑隔离出口）。
//! 出口可选：经浏览器隔离插件分配出口端口，写入 Web2API 代理池并绑到 keeper 账号。
//!
//! 运行方式：
//!   gemini-web2api-plugin serve        常驻：MultiCC 拉起，标准输入输出逐行 JSON
//!   gemini-web2api-plugin run          前台跑监督循环（不接 MultiCC；调试、测试用，Ctrl-C 退出）
//!   gemini-web2api-plugin <command>    按次：从标准输入读一个 JSON，结果一行 JSON 写到标准输出
//!
//! 只连本机几处：Web2API（127.0.0.1:8083）、MultiCC 网关与 Docker 守护进程；
//! 转发监听只绑 127.0.0.1 的转发端口。
//! 日志和 status.json 里不写 token、cookie 值或带凭据的代理 URL。

mod client;
mod commands;
mod config;
mod docker;
mod log;
mod peer;
mod proxy;
mod serve;
mod supervisor;

use serde_json::{json, Value};
use std::io::Read;
use std::sync::atomic::Ordering;
use std::sync::Arc;

pub const PLUGIN_ID: &str = "gemini-web2api";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

fn foreground(data_dir: &std::path::Path) -> i32 {
    if let Err(e) = std::fs::create_dir_all(data_dir) {
        eprintln!("创建数据目录 {} 失败：{e}", data_dir.display());
        return 1;
    }
    log::init(data_dir);
    let shared = Arc::new(supervisor::Shared::new(data_dir.to_path_buf(), config::Config::load(data_dir), None));
    let (tx, rx) = std::sync::mpsc::channel();
    shared.attach(tx);
    serve::install_signal_handlers();
    let watch = shared.clone();
    std::thread::spawn(move || loop {
        if serve::signalled() {
            // 先投递再置 stopping（理由同 serve.rs：避免监督循环先看到 stopping 直接退出丢掉 Shutdown）。
            watch.send(supervisor::Action::Shutdown);
            watch.stopping.store(true, Ordering::SeqCst);
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    });
    let proxy_shared = shared.clone();
    std::thread::spawn(move || proxy::run(proxy_shared));
    supervisor::run(shared, rx);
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
