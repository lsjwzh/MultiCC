//! 面板命令（plugin.json 的 commands 白名单）。
//!
//! 常驻时 MultiCC 把 `/api/plugins/<id>/run` 转给常驻进程，命令直接改 `Shared`、往保活线程投递动作；
//! 按次运行（旧版 MultiCC、或手动在终端跑）只能读写数据目录里的文件，要动浏览器的命令会报错。
//! 每个命令都在毫秒级返回（通道回应上限 20 秒），真正动浏览器的事由保活线程在两轮之间做。

use crate::config::Config;
use crate::keeper::{Action, Shared, STATUS_FILE};
use crate::log;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;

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
    let (resident, status, alerts) = match &ctx.shared {
        Some(s) => {
            let profile = cfg.effective_profile_dir(&ctx.data_dir);
            (true, s.state().to_json(&cfg, &profile), json!(s.active_alerts()))
        }
        None => {
            let file = std::fs::read(ctx.data_dir.join(STATUS_FILE))
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
                .unwrap_or(Value::Null);
            (false, file, json!([]))
        }
    };
    json!({
        "version": crate::VERSION,
        "resident": resident,
        "dataDir": ctx.data_dir.to_string_lossy(),
        "status": status,
        "alerts": alerts,
        "config": cfg.redacted_json(),
    })
}

fn config_set(ctx: &Ctx, input: &Value) -> Result<Value, String> {
    let before = ctx.config();
    let mut next = before.clone();
    let restart = next.apply_patch(input, &ctx.data_dir)?;
    next.save(&ctx.data_dir)?;
    if let Some(shared) = &ctx.shared {
        *shared.config.lock().unwrap_or_else(|p| p.into_inner()) = next.clone();
        if before.enabled != next.enabled {
            shared.send(if next.enabled { Action::Resume } else { Action::Pause });
        } else if restart && next.enabled {
            shared.send(Action::Restart);
        }
    }
    log::info("面板改了设置");
    Ok(json!({ "config": next.redacted_json(), "restartedBrowser": restart && next.enabled && ctx.shared.is_some() }))
}

fn action(ctx: &Ctx, action: Action) -> Result<Value, String> {
    let shared = ctx.shared.as_ref().ok_or(NOT_RESIDENT)?;
    if !shared.config().enabled && action != Action::Restart {
        return Err("同步已暂停：先点「恢复」".into());
    }
    if !shared.send(action) {
        return Err("保活线程已经停了".into());
    }
    Ok(json!({ "queued": true }))
}

pub fn run(ctx: &Ctx, command: &str, input: &Value) -> Result<Value, String> {
    match command {
        "status" => Ok(status(ctx)),
        "config-get" => Ok(json!({ "config": ctx.config().redacted_json() })),
        "config-set" => config_set(ctx, input),
        "pause" => config_set(ctx, &json!({ "enabled": false })),
        "resume" => config_set(ctx, &json!({ "enabled": true })),
        "sync-now" => action(ctx, Action::SyncNow),
        "open-login" => action(ctx, Action::OpenLogin),
        "minimize" => action(ctx, Action::Minimize),
        "reload" => action(ctx, Action::Reload),
        "restart" => action(ctx, Action::Restart),
        "logs" => {
            let n = input.get("lines").and_then(Value::as_u64).unwrap_or(200).clamp(1, 1000) as usize;
            Ok(json!({ "lines": log::tail(&ctx.data_dir, n) }))
        }
        "" => Err("没有指定命令".into()),
        other => Err(format!("不认识的命令：{other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offline(name: &str) -> Ctx {
        let dir = std::env::temp_dir().join(format!("gsk-cmd-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Ctx { data_dir: dir, shared: None }
    }

    #[test]
    fn offline_config_roundtrip_hides_token() {
        let ctx = offline("cfg");
        let out = run(&ctx, "config-set", &json!({ "adminToken": "secret-xyz", "label": "k2", "pollSecs": 30 })).unwrap();
        assert_eq!(out["config"]["hasAdminToken"], true);
        assert!(!out.to_string().contains("secret-xyz"));
        let got = run(&ctx, "config-get", &json!({})).unwrap();
        assert_eq!(got["config"]["label"], "k2");
        assert_eq!(got["config"]["pollSecs"], 30);
        assert!(!run(&ctx, "status", &json!({})).unwrap().to_string().contains("secret-xyz"));
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }

    #[test]
    fn offline_actions_need_resident_process() {
        let ctx = offline("act");
        assert_eq!(run(&ctx, "sync-now", &json!({})).unwrap_err(), NOT_RESIDENT);
        assert!(run(&ctx, "bogus", &json!({})).unwrap_err().contains("bogus"));
        assert_eq!(run(&ctx, "status", &json!({})).unwrap()["resident"], false);
        let _ = std::fs::remove_dir_all(&ctx.data_dir);
    }
}
