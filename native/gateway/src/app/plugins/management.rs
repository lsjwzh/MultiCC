use super::{
    catalog, decoded, discovery, error_json, express,
    install::{self, Change, Failure, Stage},
    segments, RequestCtx,
};
use crate::app::App;
use axum::{
    body::Body,
    http::{Method, Response},
};
use multicc_core::{http_gate, plugin_routes::catalog::API_VERSION};
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    List,
    Catalog,
    Refresh,
    Install,
    Uninstall,
    Rollback,
    Run,
    Start,
    Stop,
    Restart,
    OptionsRead,
    OptionsPost,
}

pub(super) fn claim(method: &Method, path: &str) -> Option<Operation> {
    use Operation::*;
    let parts = segments(path)?;
    let eq = |a: &str, b: &str| a.eq_ignore_ascii_case(b);
    let operation = match parts.as_slice() {
        [plugins] if eq(plugins, "plugins") => List,
        [plugins, catalog] if eq(plugins, "plugins") && eq(catalog, "catalog") => Catalog,
        [plugins, catalog, refresh]
            if eq(plugins, "plugins") && eq(catalog, "catalog") && eq(refresh, "refresh") =>
        {
            Refresh
        }
        [plugins, _, op] if eq(plugins, "plugins") => match op.to_ascii_lowercase().as_str() {
            "install" => Install,
            "uninstall" => Uninstall,
            "rollback" => Rollback,
            "run" => Run,
            "start" => Start,
            "stop" => Stop,
            "restart" => Restart,
            _ => return None,
        },
        _ => return None,
    };
    match (matches!(operation, List | Catalog), method.as_str()) {
        (true, "GET" | "HEAD") | (false, "POST") => Some(operation),
        (true, "OPTIONS") => Some(OptionsRead),
        (false, "OPTIONS") => Some(OptionsPost),
        _ => None,
    }
}

fn guard(ctx: &RequestCtx, local: bool) -> Result<(), Failure> {
    if !local {
        return Err(Failure::new(
            403,
            "localOnly",
            "请在这台电脑上安装、卸载插件",
        ));
    }
    if let Some(origin) = ctx.headers.get("origin").filter(|s| !s.is_empty()) {
        let host = url::Url::parse(origin).ok().and_then(|url| {
            let host = url.host_str()?;
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            })
        });
        if host
            .as_deref()
            .is_none_or(|host| Some(host) != ctx.headers.get("host"))
        {
            return Err(Failure::new(
                403,
                "crossOrigin",
                "只接受 MultiCC 自己页面发来的安装、卸载请求",
            ));
        }
    }
    Ok(())
}

async fn stage_operation(
    app: &Arc<App>,
    op: Operation,
    id: &str,
) -> Result<(Stage, Change), Failure> {
    let roots = discovery::roots(app);
    let root = roots[1].0.clone();
    let present = {
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || discovery::find(&roots, &id))
            .await
            .map_err(Failure::internal)?
    };
    if op != Operation::Install && present.as_ref().is_some_and(|p| p.source == "builtin") {
        return Err(Failure::new(
            403,
            "inProgramDir",
            format!("插件 {id} 放在程序目录的 plugins/ 里"),
        ));
    }
    if op == Operation::Install {
        let catalog::CatalogView {
            payload,
            mut assets,
        } = catalog::payload(app, true)
            .await
            .map_err(Failure::internal)?;
        let row = discovery::items(&payload["plugins"])
            .iter()
            .find(|r| r["id"] == id);
        let Some(row) = row.filter(|r| r["listed"] == true && r["distribution"] == "optional")
        else {
            return Err(Failure::new(
                404,
                "notListed",
                format!("插件 {id} 不在插件列表里，或者是内置插件"),
            ));
        };
        let Some(asset) = assets.remove(id) else {
            let mut fault = Failure::new(
                409,
                "notInstallable",
                format!(
                    "插件 {id} 现在不能安装（{}）",
                    row["state"].as_str().unwrap_or("")
                ),
            );
            fault.state = Some(row["state"].clone());
            return Err(fault);
        };
        if row["local"]["source"] == "builtin" {
            return Err(Failure::new(
                409,
                "inProgramDir",
                format!("插件 {id} 放在程序目录的 plugins/ 里，先把它移走再从列表安装"),
            ));
        }
        let bytes = install::download(&asset).await?;
        let version = asset.version;
        let id = id.to_owned();
        return tokio::task::spawn_blocking(move || {
            let stage = Stage::prepare(&root, &id, &version, bytes)?;
            Ok((stage, Change::Install(version)))
        })
        .await
        .map_err(Failure::internal)?;
    }
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let change = if op == Operation::Uninstall {
            Change::Uninstall
        } else {
            Change::Rollback
        };
        Ok((Stage::create(&root, &id)?, change))
    })
    .await
    .map_err(Failure::internal)?
}

async fn change(app: Arc<App>, op: Operation, id: String) -> Result<Value, Failure> {
    if !discovery::install_id(&id) {
        return Err(Failure::new(
            400,
            "invalidId",
            format!("invalid plugin id: {id}"),
        ));
    }
    // The task owns its lock through staging, mutation and resident reconciliation.
    // A client disconnect cannot leave the resident suspended mid-transaction.
    let _lock = app
        .channels
        .changes
        .try_lock()
        .map_err(|_| Failure::new(409, "busy", format!("{id} is being changed already")))?;
    if matches!(op, Operation::Start | Operation::Stop | Operation::Restart) {
        let roots = discovery::roots(&app);
        let name = id.clone();
        let found = tokio::task::spawn_blocking(move || discovery::find(&roots, &name))
            .await
            .map_err(Failure::internal)?;
        let Some(plugin) = found else {
            return Err(Failure::new(
                404,
                "notInstalled",
                format!("插件 {id} 不存在"),
            ));
        };
        if plugin.manifest["engine"]["resident"] != true {
            return Err(Failure::new(
                409,
                "notResident",
                format!("插件 {id} 不是常驻插件"),
            ));
        }
        if op != Operation::Stop && app.channels.row(&id).get("unsupported").is_some() {
            return Err(Failure::new(
                409,
                "unsupported",
                format!("插件 {id} 无法在当前平台启动"),
            ));
        }
        if op == Operation::Restart {
            app.channels.suspend(&id).await.map_err(Failure::internal)?;
            let enabled = app.channels.set_enabled(&id, true).await;
            let resumed = app.channels.resume(&id).await;
            enabled.and(resumed).map_err(Failure::internal)?;
        } else {
            app.channels
                .set_enabled(&id, op == Operation::Start)
                .await
                .map_err(Failure::internal)?;
        }
        return Ok(json!({"ok":true,"plugin":app.channels.row(&id)}));
    }
    let (stage, change) = stage_operation(&app, op, &id).await?;
    app.channels.suspend(&id).await.map_err(Failure::internal)?;
    let root = discovery::roots(&app)[1].0.clone();
    let name = id.clone();
    let result = tokio::task::spawn_blocking(move || stage.change(&root, &name, change)).await;
    let resumed = app.channels.resume(&id).await;
    let result = result.map_err(Failure::internal)??;
    resumed.map_err(Failure::internal)?;
    let mut payload = catalog::payload(&app, true)
        .await
        .map_err(Failure::internal)?
        .payload;
    payload["ok"] = json!(true);
    payload["result"] = result;
    Ok(payload)
}

pub(super) async fn handle(
    app: &Arc<App>,
    op: Operation,
    ctx: &RequestCtx,
    body: &Value,
    peer: &str,
) -> Response<Body> {
    use Operation::*;
    let local = http_gate::is_local_request(peer, &ctx.headers);
    match op {
        OptionsRead => return super::super::options(ctx, "GET,HEAD"),
        OptionsPost => return super::super::options(ctx, "POST"),
        List => {
            let roots = discovery::roots(app);
            return match tokio::task::spawn_blocking(move || {
                let (plugins, conflicts) = discovery::scan(&roots);
                json!({"pluginApi":API_VERSION,"plugins":plugins.iter().map(discovery::Plugin::dto).collect::<Vec<_>>(),"conflicts":conflicts})
            }).await {
                Ok(value) => express::json(ctx, 200, &value, &[]),
                Err(e) => error_json(ctx, 500, &e.to_string()),
            };
        }
        Catalog | Refresh => {
            if op == Refresh {
                catalog::refresh(app).await;
            }
            return match catalog::payload(app, local).await {
                Ok(view) => {
                    let headers = if op == Catalog {
                        &[("Cache-Control", "no-store")][..]
                    } else {
                        &[]
                    };
                    express::json(ctx, 200, &view.payload, headers)
                }
                Err(e) => error_json(ctx, 500, &e.to_string()),
            };
        }
        _ => {}
    }
    let Some(parts) = segments(&ctx.path) else {
        return error_json(ctx, 500, "plugin route claimed without path");
    };
    let id = match decoded(ctx, parts[1]) {
        Ok(id) => id,
        Err(response) => return response,
    };
    if op == Run {
        return super::command::handle(app, ctx, &id, body).await;
    }
    if let Err(e) = guard(ctx, local) {
        return express::json(ctx, e.status, &e.payload(), &[]);
    }
    match tokio::spawn(change(app.clone(), op, id)).await {
        Ok(Ok(value)) => express::json(ctx, 200, &value, &[]),
        Ok(Err(e)) => express::json(ctx, e.status, &e.payload(), &[]),
        Err(e) => error_json(ctx, 500, &e.to_string()),
    }
}
