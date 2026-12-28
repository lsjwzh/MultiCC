//! 面板命令（plugin.json 的 commands 白名单）。
//!
//! 常驻时 MultiCC 把 `/api/plugins/<id>/run` 转给常驻进程：启停/绑定类命令投递给监督循环异步执行（毫秒级返回，
//! 面板随后轮询 status）；status 读监督循环最近一轮快照。按次运行（无状态）时只读文件与现场探活，
//! doctor / isolation-status / quota 等纯检查命令在两种模式都能跑。

use crate::client;
use crate::config::Config;
use crate::server;
use crate::log;
use crate::peer;
use crate::proxy;
use crate::supervisor::{Action, Shared, STATUS_FILE};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub struct Ctx {
    pub data_dir: PathBuf,
    pub shared: Option<Arc<Shared>>,
}

impl Ctx {
    fn config(&self) -> Config {
        match &self.shared {
            Some(s) => s.config(),
            None => Config::load(&self.data_dir),
        }
    }
}

const NOT_RESIDENT: &str = "插件没有常驻运行：这个操作要由 MultiCC 拉起的常驻进程来做（需要支持常驻插件的 MultiCC）";

fn status(ctx: &Ctx) -> Value {
    let cfg = ctx.config();
    let (resident, snapshot, alerts) = match &ctx.shared {
        Some(s) => {
            let snap = s.state();
            let alerts = snap.get("alerts").cloned().unwrap_or_else(|| json!([]));
            (true, snap, alerts)
        }
        None => {
            let file = std::fs::read(ctx.data_dir.join(STATUS_FILE))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            let alerts = file.get("alerts").cloned().unwrap_or_else(|| json!([]));
            (false, file, alerts)
        }
    };
    json!({
        "version": crate::VERSION,
        "resident": resident,
        "dataDir": ctx.data_dir.to_string_lossy(),
        "status": snapshot,
        "alerts": alerts,
        "config": cfg.redacted_json(),
    })
}

fn config_set(ctx: &Ctx, input: &Value) -> Result<Value, String> {
    let old = ctx.config();
    let mut next = old.clone();
    next.apply_patch(input)?;
    next.save(&ctx.data_dir)?;
    if let Some(shared) = &ctx.shared {
        *shared.config.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
        // 转发开关/路由名/转发端口变了要同步网关路由：关转发或改路由时先按旧配置
        // 注销旧路由（只删指向旧转发端口的），从关到开或改到新路由时按新配置注册。
        // 监督循环每轮也会对账兜底，这里同步处理让面板立刻看到结果。
        let route_changed = old.forward_route != next.forward_route || old.forward_port != next.forward_port;
        if !next.forward_enabled || route_changed {
            // 按旧配置注销（remove_route 有归属校验，只删指向旧转发端口的路由）：
            // 关转发时连同旧名/旧端口残留一起收掉，改路由时先撤旧的再建新的。
            peer::remove_route(&old);
        }
        if next.forward_enabled && (!old.forward_enabled || route_changed) {
            wait_forward_listening(&next);
            // 走对账而不是裸 ensure：端口没真绑上（被占用）时不注册路由。
            peer::reconcile_route(&next);
        }
    }
    log::info("面板改了设置");
    Ok(json!({ "config": next.redacted_json() }))
}

/// 转发线程按新配置重绑监听需要一点时间（轮询周期约 200ms）：注册网关路由前先等
/// 端口真在监听，避免路由指向一个还没绑上、或被别的进程占着的端口。
fn wait_forward_listening(cfg: &Config) -> bool {
    // 总等待约 2 秒封顶（单次自检探针自身的超时另计）；路由注册的成败由对账决定，
    // 等不到也只是这次不注册，监督循环每轮会再对账。
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if proxy::listening(cfg.forward_port) {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return proxy::listening(cfg.forward_port);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn action(ctx: &Ctx, action: Action) -> Result<Value, String> {
    let shared = ctx.shared.as_ref().ok_or(NOT_RESIDENT)?;
    if !shared.send(action) {
        return Err("监督循环已经停了".into());
    }
    Ok(json!({ "queued": true }))
}

fn push_check(checks: &mut Vec<Value>, name: &str, ok: bool, detail: String) {
    checks.push(json!({ "name": name, "ok": ok, "detail": detail }));
}

fn doctor(ctx: &Ctx) -> Value {
    let cfg = ctx.config();
    let mut checks: Vec<Value> = Vec::new();

    // 1) 包内原生二进制：存在且 --version 可运行。
    let binary = server::resolve_binary(&cfg);
    let version = server::binary_version(&binary);
    push_check(
        &mut checks,
        "serverBinary",
        version.is_some(),
        match &version {
            Some(v) => format!("{v} · {}", binary.display()),
            None => format!(
                "找不到或不可运行：{}（先运行 scripts/build.sh 构建包内二进制，或在设置里填服务二进制路径）",
                binary.display()
            ),
        },
    );

    // 2) 数据文件：插件数据目录的 gemini.db（从 Docker 迁移时需预先拷入；全新装则服务进程首启自动建库）。
    let db = server::db_path(&ctx.data_dir);
    let db_bytes = std::fs::metadata(&db).map(|m| m.len()).unwrap_or(0);
    push_check(
        &mut checks,
        "dbFile",
        db.is_file(),
        if db.is_file() {
            format!("{}（{} 字节）", db.display(), db_bytes)
        } else {
            format!("{} 不存在（首次拉起服务进程时会自动建库；从 Docker 版迁移需先拷入旧库）", db.display())
        },
    );

    let env_map = std::fs::read_to_string(&cfg.env_file)
        .map(|text| client::parse_env_file(&text))
        .unwrap_or_default();
    let has_admin = env_map.get("ADMIN_TOKEN").is_some_and(|v| !v.trim().is_empty());
    let has_api = env_map.get("API_KEY").is_some_and(|v| !v.trim().is_empty());
    push_check(
        &mut checks,
        "envFile",
        has_admin && has_api,
        format!(
            "{}：ADMIN_TOKEN {}、API_KEY {}",
            cfg.env_file,
            if has_admin { "已配" } else { "缺失" },
            if has_api { "已配" } else { "缺失" }
        ),
    );

    let health = client::models_health(&cfg);
    let health_ok = health.get("ok").and_then(Value::as_bool) == Some(true);
    push_check(
        &mut checks,
        "models",
        health_ok,
        if health_ok {
            format!("{} 个模型，{}ms", health.get("count").and_then(Value::as_u64).unwrap_or(0), health.get("latencyMs").and_then(Value::as_u64).unwrap_or(0))
        } else {
            health.get("error").and_then(Value::as_str).unwrap_or("").to_string()
        },
    );

    // 服务进程本身：常驻模式看子进程存活；按次模式以 models 探活为准（进程归常驻进程管）。
    let (proc_ok, proc_detail) = match &ctx.shared {
        Some(shared) => {
            let sum = server::summary(shared, &cfg);
            let running = sum.get("running").and_then(Value::as_bool) == Some(true);
            (
                running,
                if running {
                    format!(
                        "运行中 pid {}（{}）",
                        sum.get("pid").and_then(Value::as_i64).unwrap_or(0),
                        sum.get("version").and_then(Value::as_str).unwrap_or("?")
                    )
                } else {
                    "服务进程未运行（自动托管开启时监督循环会拉起它）".to_string()
                },
            )
        }
        None => (
            health_ok,
            if health_ok {
                "按次模式：服务有响应（进程状态需常驻模式确认）".to_string()
            } else {
                "按次模式：服务无响应".to_string()
            },
        ),
    };
    push_check(&mut checks, "serverProcess", proc_ok, proc_detail);

    match client::keeper_account(&cfg) {
        Ok(account) if account.get("found").and_then(Value::as_bool) == Some(true) => {
            let healthy = account.get("health").and_then(Value::as_str) == Some("ok");
            push_check(
                &mut checks,
                "keeperAccount",
                healthy,
                format!(
                    "账号 #{} health={} proxy_id={}（label={}）",
                    account.get("id").and_then(Value::as_i64).unwrap_or(0),
                    account.get("health").and_then(Value::as_str).unwrap_or("?"),
                    account.get("proxyId").and_then(Value::as_i64).unwrap_or(0),
                    cfg.keeper_label
                ),
            );
        }
        Ok(_) => push_check(&mut checks, "keeperAccount", false, format!("还没同步到 keeper 账号（label={}）", cfg.keeper_label)),
        Err(e) => push_check(&mut checks, "keeperAccount", false, e),
    }

    match client::runtime_config(&cfg) {
        Ok(runtime) => push_check(
            &mut checks,
            "runtimeConfig",
            true,
            format!(
                "请求超时 {}s，重试 {} 次（超时重试 {}），空闲超时 {}s",
                runtime.get("requestTimeoutSec").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                runtime.get("retryAttempts").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                runtime.get("retryOnTimeout").map(|v| v.to_string()).unwrap_or_else(|| "?".into()),
                runtime.get("streamIdleTimeoutSec").map(|v| v.to_string()).unwrap_or_else(|| "?".into())
            ),
        ),
        Err(e) => push_check(&mut checks, "runtimeConfig", false, e),
    }

    let present = peer::plugins_present(&cfg);
    push_check(
        &mut checks,
        "keeperPlugin",
        present.get("keeperInstalled").and_then(Value::as_bool) == Some(true),
        if present.get("ok").and_then(Value::as_bool) == Some(true) {
            format!("{} 已安装={}", cfg.keeper_plugin_id, present.get("keeperInstalled").cloned().unwrap_or(Value::Null))
        } else {
            present.get("error").and_then(Value::as_str).unwrap_or("").to_string()
        },
    );

    let keeper = peer::keeper_status(&cfg);
    let keeper_ok = keeper.get("ok").and_then(Value::as_bool) == Some(true)
        && keeper.get("loggedIn").and_then(Value::as_bool) == Some(true);
    push_check(
        &mut checks,
        "keeperLogin",
        keeper_ok,
        if keeper.get("ok").and_then(Value::as_bool) == Some(true) {
            format!(
                "resident={} loggedIn={} cookieCount={} lastPush={}",
                keeper.get("resident").cloned().unwrap_or(Value::Null),
                keeper.get("loggedIn").cloned().unwrap_or(Value::Null),
                keeper.get("cookieCount").and_then(Value::as_i64).map(|n| n.to_string()).unwrap_or_else(|| "?".into()),
                keeper.get("lastPushAt").and_then(Value::as_str).unwrap_or("")
            )
        } else {
            keeper.get("error").and_then(Value::as_str).unwrap_or("").to_string()
        },
    );

    let identity = cfg.isolation_identity.trim().to_string();
    if identity.is_empty() {
        push_check(&mut checks, "isolation", true, "未配置隔离身份（直连）".to_string());
    } else {
        let profile = peer::isolation_profile(&cfg, &identity);
        let found = profile.get("found").and_then(Value::as_bool) == Some(true);
        push_check(
            &mut checks,
            "isolation",
            found,
            if found {
                format!("{}（{}）", profile.get("name").and_then(Value::as_str).unwrap_or(""), profile.get("running").cloned().unwrap_or(Value::Null))
            } else if profile.get("ok").and_then(Value::as_bool) == Some(true) {
                format!("身份 {} 不存在", identity)
            } else {
                profile.get("error").and_then(Value::as_str).unwrap_or("").to_string()
            },
        );
        if found {
            match peer::isolation_egress(&cfg, &identity) {
                Ok(egress) => push_check(
                    &mut checks,
                    "isolationEgress",
                    true,
                    format!(
                        "出口 {}",
                        egress.get("proxyUrl").and_then(Value::as_str).unwrap_or("")
                    ),
                ),
                Err(e) => push_check(&mut checks, "isolationEgress", false, e),
            }
        }
    }

    if !cfg.forward_enabled {
        push_check(&mut checks, "forwardProxy", true, "转发未启用（客户端直连 Web2API）".to_string());
        let route = peer::route_status(&cfg);
        let stale_ours = route.get("registered").and_then(Value::as_bool) == Some(true)
            && route.get("target").and_then(Value::as_str).unwrap_or("").trim_end_matches('/') == cfg.route_target().trim_end_matches('/');
        push_check(
            &mut checks,
            "forwardRoute",
            !stale_ours,
            if stale_ours {
                format!("转发已关闭，但网关路由 {} 仍指向转发端口 {}（监督循环将自动注销，稍后复跑体检）", cfg.forward_route, cfg.route_target())
            } else {
                "未启用".to_string()
            },
        );
    } else {
        let route = peer::route_status(&cfg);
        let fh = peer::forward_health(&cfg, &route);
        let listening = fh.get("listening").and_then(Value::as_bool) == Some(true);
        let e2e = fh.get("endToEnd").cloned().unwrap_or(Value::Null);
        let e2e_ok = e2e.get("ok").and_then(Value::as_bool) == Some(true);
        push_check(
            &mut checks,
            "forwardProxy",
            listening && e2e_ok,
            if listening && e2e_ok {
                format!(
                    "{} 监听中，端到端 {} 个模型",
                    cfg.forward_url(),
                    e2e.get("count").and_then(Value::as_u64).unwrap_or(0)
                )
            } else if !listening {
                format!("{} 没有监听（端口被占或转发未起）", cfg.forward_url())
            } else {
                format!("{} 监听中，但端到端探活失败：{}", cfg.forward_url(), e2e.get("error").and_then(Value::as_str).unwrap_or("?"))
            },
        );
        let route_ok = route.get("ok").and_then(Value::as_bool) == Some(true)
            && route.get("matches").and_then(Value::as_bool) == Some(true);
        push_check(
            &mut checks,
            "forwardRoute",
            route_ok,
            if route_ok {
                format!("{} -> {}（经网关 {}）", cfg.forward_route, cfg.route_target(), cfg.route_url())
            } else if route.get("registered").and_then(Value::as_bool) == Some(true) {
                format!("路由 {} 指向 {}，期望 {}", cfg.forward_route, route.get("target").and_then(Value::as_str).unwrap_or("?"), cfg.route_target())
            } else if let Some(err) = route.get("error").and_then(Value::as_str) {
                format!("路由对账失败：{err}")
            } else {
                format!("路由 {} 未注册（监督循环会自动注册）", cfg.forward_route)
            },
        );
    }

    let passed = checks.iter().filter(|c| c.get("ok").and_then(Value::as_bool) == Some(true)).count();
    let total = checks.len();
    json!({
        "checks": checks,
        "summary": { "ok": passed == total, "passed": passed, "total": total },
        "config": cfg.redacted_json(),
    })
}

fn isolation_status(ctx: &Ctx, input: &Value) -> Value {
    let cfg = ctx.config();
    let identity = input
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::trim)
        .unwrap_or(cfg.isolation_identity.as_str())
        .to_string();
    if identity.is_empty() {
        return json!({
            "configured": false,
            "isolationPluginId": cfg.isolation_plugin_id,
            "detail": "未配置隔离身份（直连）。在设置里填浏览器隔离的身份 id 并保存后，可点「绑定出口」。",
        });
    }
    let profile = peer::isolation_profile(&cfg, &identity);
    let found = profile.get("found").and_then(Value::as_bool) == Some(true);
    let egress = if found {
        match peer::isolation_egress(&cfg, &identity) {
            Ok(mut value) => {
                // egress 里是未脱敏的本机代理 URL，只供绑定内部使用；回面板前必须脱敏。
                if let Some(u) = value.get("proxyUrl").and_then(Value::as_str).map(str::to_string) {
                    value["proxyUrl"] = json!(client::redact_url(&u));
                }
                value
            }
            Err(e) => json!({ "error": e }),
        }
    } else {
        Value::Null
    };
    // 是否已绑到 keeper 账号（只读核对，不读到就报 unknown 而不是 false）。
    let (bound, bound_proxy) = match (client::keeper_account(&cfg), client::proxies(&cfg)) {
        (Ok(account), Ok(pool)) => {
            let bound_id = account.get("proxyId").and_then(Value::as_i64).unwrap_or(0);
            if bound_id > 0 {
                match pool.iter().find(|p| p.get("id").and_then(Value::as_i64) == Some(bound_id)) {
                    Some(entry) => {
                        let ours = entry.get("name").and_then(Value::as_str) == Some(cfg.isolation_proxy_name().as_str());
                        (Value::Bool(ours), entry.clone())
                    }
                    None => (Value::Bool(false), Value::Null),
                }
            } else {
                (Value::Bool(false), Value::Null)
            }
        }
        _ => (Value::Null, Value::Null),
    };
    json!({
        "configured": true,
        "identity": identity,
        "profile": profile,
        "egress": egress,
        "bound": bound,
        "boundProxy": bound_proxy,
        "proxyName": cfg.isolation_proxy_name(),
    })
}

fn forward_status(ctx: &Ctx) -> Value {
    let cfg = ctx.config();
    let route = peer::route_status(&cfg);
    peer::forward_health(&cfg, &route)
}

fn forward_set(ctx: &Ctx, enabled: bool) -> Result<Value, String> {
    let shared = ctx.shared.as_ref().ok_or(NOT_RESIDENT)?;
    let mut next = ctx.config();
    next.forward_enabled = enabled;
    next.save(&ctx.data_dir)?;
    *shared.config.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
    // 转发线程按新配置在 ~200ms 内启停监听；启用时先等端口真绑上再对账路由，
    // 停用时只注销确实指向本插件端口的路由（同名用户路由不动）。
    let route = if enabled {
        wait_forward_listening(&next);
        peer::reconcile_route(&next)
    } else {
        peer::remove_route(&next)
    };
    log::info(&format!(
        "{}转发：{}（路由 ok={} removed={} skipped={} registered={}）",
        if enabled { "启用" } else { "停用" },
        next.forward_url(),
        route.get("ok").and_then(Value::as_bool).unwrap_or(false),
        route.get("removed").and_then(Value::as_bool).unwrap_or(false),
        route.get("skipped").and_then(Value::as_bool).unwrap_or(false),
        route.get("registered").and_then(Value::as_bool).unwrap_or(false)
    ));
    Ok(json!({
        "queued": true,
        "forwardEnabled": enabled,
        "route": route,
        "config": next.redacted_json(),
    }))
}

pub fn run(ctx: &Ctx, command: &str, input: &Value) -> Result<Value, String> {
    match command {
        "status" => Ok(status(ctx)),
        "quota" => {
            let cfg = ctx.config();
            if let Some(shared) = &ctx.shared {
                let mut quota = shared.quota.get(&cfg)?;
                if let Some(enabled) = shared.state()["runtimeConfig"]["multiTurn"].as_bool() {
                    quota["multiTurn"] = json!(enabled);
                }
                Ok(quota)
            } else {
                client::quota::fetch(&cfg)
            }
        }
        "config-get" => Ok(json!({ "config": ctx.config().redacted_json() })),
        "config-set" => config_set(ctx, input),
        "start" => action(ctx, Action::Start),
        "stop" => action(ctx, Action::Stop),
        "restart" => action(ctx, Action::Restart),
        "isolation-bind" => action(ctx, Action::BindIsolation),
        "isolation-unbind" => action(ctx, Action::UnbindIsolation),
        "forward-status" => Ok(forward_status(ctx)),
        "forward-enable" => forward_set(ctx, true),
        "forward-disable" => forward_set(ctx, false),
        "doctor" => Ok(doctor(ctx)),
        "isolation-status" => Ok(isolation_status(ctx, input)),
        "logs" => {
            let n = input.get("lines").and_then(Value::as_u64).unwrap_or(200).clamp(1, 1000) as usize;
            let source = input.get("source").and_then(Value::as_str).unwrap_or("supervisor");
            if source == "server" || source == "docker" {
                // docker 是旧面板的取值，兼容映射到本地服务进程日志。
                Ok(json!({ "source": "server", "lines": server::logs(&ctx.data_dir, n) }))
            } else {
                Ok(json!({ "source": "supervisor", "lines": log::tail(&ctx.data_dir, n) }))
            }
        }
        "" => Err("没有指定命令".into()),
        other => Err(format!("不认识的命令：{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline(name: &str) -> Ctx {
        let dir = std::env::temp_dir().join(format!("gwa-cmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Ctx { data_dir: dir, shared: None }
    }

    #[test]
    fn offline_actions_need_resident_process() {
        let ctx = offline("act");
        assert_eq!(run(&ctx, "start", &json!({})).unwrap_err(), NOT_RESIDENT);
        assert_eq!(run(&ctx, "isolation-bind", &json!({})).unwrap_err(), NOT_RESIDENT);
        assert!(run(&ctx, "bogus", &json!({})).unwrap_err().contains("bogus"));
        assert_eq!(run(&ctx, "status", &json!({})).unwrap()["resident"], false);
        let iso = run(&ctx, "isolation-status", &json!({})).unwrap();
        assert_eq!(iso["configured"], false);
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }
}
