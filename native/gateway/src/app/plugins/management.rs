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
use std::{collections::HashMap, sync::Arc};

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

struct Prepared {
    id: String,
    stage: Stage,
    change: Change,
    had_current: bool,
}

#[allow(clippy::too_many_arguments)]
fn resolve_dependency(
    id: &str,
    required: Option<&str>,
    root: bool,
    candidates: &HashMap<String, catalog::Candidate>,
    installed: &HashMap<String, String>,
    visiting: &mut Vec<String>,
    selected: &mut HashMap<String, String>,
    order: &mut Vec<String>,
) -> Result<(), Failure> {
    if !root {
        if let Some(version) = installed.get(id) {
            if required.is_none_or(|range| catalog::satisfies(version, range)) {
                return Ok(());
            }
        }
    }
    if let Some(version) = selected.get(id) {
        if required.is_none_or(|range| catalog::satisfies(version, range)) {
            return Ok(());
        }
        return Err(Failure::new(
            409,
            "dependencyVersion",
            format!("插件 {id} 的依赖版本范围冲突"),
        ));
    }
    if let Some(position) = visiting.iter().position(|item| item == id) {
        let mut chain = visiting[position..].to_vec();
        chain.push(id.to_owned());
        return Err(Failure::new(
            409,
            "dependencyCycle",
            format!("插件依赖形成循环：{}", chain.join(" -> ")),
        ));
    }
    let candidate = candidates.get(id).ok_or_else(|| {
        Failure::new(
            409,
            "dependencyMissing",
            format!("找不到插件 {id} 的可安装版本"),
        )
    })?;
    if required.is_some_and(|range| !catalog::satisfies(&candidate.asset.version, range)) {
        return Err(Failure::new(
            409,
            "dependencyVersion",
            format!("插件 {id} 没有满足 {required:?} 的版本"),
        ));
    }
    visiting.push(id.to_owned());
    for dependency in &candidate.dependencies {
        if dependency.required {
            resolve_dependency(
                &dependency.id,
                Some(&dependency.version),
                false,
                candidates,
                installed,
                visiting,
                selected,
                order,
            )?;
        }
    }
    visiting.pop();
    selected.insert(id.to_owned(), candidate.asset.version.clone());
    order.push(id.to_owned());
    Ok(())
}

async fn stage_operation(
    app: &Arc<App>,
    op: Operation,
    id: &str,
) -> Result<Vec<Prepared>, Failure> {
    let roots = discovery::roots(app);
    let root = roots[1].0.clone();
    let present = {
        let id = id.to_owned();
        let roots_for_find = roots.clone();
        tokio::task::spawn_blocking(move || discovery::find(&roots_for_find, &id))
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
    if op == Operation::Uninstall {
        let (plugins, _) = discovery::scan(&roots);
        let dependents: Vec<_> = plugins
            .iter()
            .filter(|plugin| plugin.id != id)
            .filter(|plugin| {
                discovery::items(&plugin.manifest["dependencies"])
                    .iter()
                    .any(|dependency| {
                        dependency["id"] == id && dependency["required"].as_bool().unwrap_or(true)
                    })
            })
            .map(|plugin| plugin.id.clone())
            .collect();
        if !dependents.is_empty() {
            return Err(Failure::new(
                409,
                "dependencyInUse",
                format!("插件 {id} 仍被 {} 依赖，不能卸载", dependents.join(", ")),
            ));
        }
    }
    if op == Operation::Install {
        let catalog::CatalogView {
            payload,
            candidates,
            ..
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
        let Some(_candidate) = candidates.get(id) else {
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
        if !matches!(row["state"].as_str(), Some("installable" | "update")) {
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
        }
        if row["local"]["source"] == "builtin" {
            return Err(Failure::new(
                409,
                "inProgramDir",
                format!("插件 {id} 放在程序目录的 plugins/ 里，先把它移走再从列表安装"),
            ));
        }
        let installed: HashMap<_, _> = discovery::items(&payload["plugins"])
            .iter()
            .filter_map(|plugin| {
                Some((
                    plugin["id"].as_str()?.to_owned(),
                    plugin["installedVersion"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let mut selected = HashMap::new();
        let mut order = Vec::new();
        resolve_dependency(
            id,
            None,
            true,
            &candidates,
            &installed,
            &mut Vec::new(),
            &mut selected,
            &mut order,
        )?;
        let mut prepared = Vec::new();
        for plugin_id in order {
            let candidate = candidates.get(&plugin_id).ok_or_else(|| {
                Failure::new(
                    409,
                    "dependencyMissing",
                    format!("找不到插件 {plugin_id} 的安装包"),
                )
            })?;
            let bytes = install::download(&candidate.asset).await?;
            let version = candidate.asset.version.clone();
            let dependencies = candidate.dependencies.clone();
            let id_for_stage = plugin_id.clone();
            let version_for_stage = version.clone();
            let id_for_prepare = id_for_stage.clone();
            let root_for_stage = root.clone();
            let stage = tokio::task::spawn_blocking(move || {
                Stage::prepare(
                    &root_for_stage,
                    &id_for_prepare,
                    &version_for_stage,
                    bytes,
                    &dependencies,
                )
            })
            .await
            .map_err(Failure::internal)??;
            prepared.push(Prepared {
                id: plugin_id,
                stage,
                change: Change::Install(version),
                had_current: installed.contains_key(&id_for_stage),
            });
        }
        return Ok(prepared);
    }
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || {
        let change = if op == Operation::Uninstall {
            Change::Uninstall
        } else {
            Change::Rollback
        };
        Ok(vec![Prepared {
            id: id.clone(),
            stage: Stage::create(&root, &id)?,
            change,
            had_current: true,
        }])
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
    let prepared = stage_operation(&app, op, &id).await?;
    let changed_ids: Vec<_> = prepared.iter().map(|item| item.id.clone()).collect();
    let mut suspended: Vec<String> = Vec::new();
    for changed_id in &changed_ids {
        if let Err(error) = app.channels.suspend(changed_id).await {
            for resumed_id in suspended {
                let _ = app.channels.resume(&resumed_id).await;
            }
            return Err(Failure::internal(error));
        }
        suspended.push(changed_id.clone());
    }
    let root = discovery::roots(&app)[1].0.clone();
    let mut results = Vec::new();
    let mut applied = Vec::new();
    for item in prepared {
        let item_id = item.id.clone();
        let had_current = item.had_current;
        let root_for_change = root.clone();
        let id_for_change = item_id.clone();
        let result = tokio::task::spawn_blocking(move || {
            item.stage
                .change(&root_for_change, &id_for_change, item.change)
        })
        .await
        .map_err(Failure::internal)?;
        match result {
            Ok(value) => {
                applied.push((item_id, had_current));
                results.push(value);
            }
            Err(error) => {
                for (rollback_id, rollback_had_current) in applied.into_iter().rev() {
                    let root_for_rollback = root.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        let stage = Stage::create(&root_for_rollback, &rollback_id)?;
                        if rollback_had_current {
                            stage.change(&root_for_rollback, &rollback_id, Change::Rollback)
                        } else {
                            stage.change(&root_for_rollback, &rollback_id, Change::Uninstall)
                        }
                    })
                    .await;
                }
                for resumed_id in suspended {
                    let _ = app.channels.resume(&resumed_id).await;
                }
                return Err(error);
            }
        }
    }
    for resumed_id in suspended {
        app.channels
            .resume(&resumed_id)
            .await
            .map_err(Failure::internal)?;
    }
    let mut result = results.pop().unwrap_or_else(|| json!({}));
    if changed_ids.len() > 1 {
        result["installed"] = json!(changed_ids);
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    fn candidate(dependencies: Vec<catalog::Dependency>) -> catalog::Candidate {
        catalog::Candidate {
            asset: catalog::Asset {
                version: "1.0.0".into(),
                url: Url::parse("https://github.com/example/plugin.zip").unwrap(),
                sha256: "a".repeat(64),
                size: 1,
                local: false,
            },
            dependencies,
        }
    }

    fn dependency(id: &str) -> catalog::Dependency {
        catalog::Dependency {
            id: id.into(),
            version: ">=1.0.0".into(),
            required: true,
        }
    }

    #[test]
    fn resolves_required_dependencies_before_root() {
        let mut candidates = HashMap::new();
        candidates.insert("web2api".into(), candidate(vec![dependency("keeper")]));
        candidates.insert("keeper".into(), candidate(Vec::new()));
        let mut selected = HashMap::new();
        let mut order = Vec::new();
        resolve_dependency(
            "web2api",
            None,
            true,
            &candidates,
            &HashMap::new(),
            &mut Vec::new(),
            &mut selected,
            &mut order,
        )
        .unwrap();
        assert_eq!(order, ["keeper", "web2api"]);
    }

    #[test]
    fn rejects_dependency_cycles() {
        let mut candidates = HashMap::new();
        candidates.insert("a".into(), candidate(vec![dependency("b")]));
        candidates.insert("b".into(), candidate(vec![dependency("a")]));
        let error = resolve_dependency(
            "a",
            None,
            true,
            &candidates,
            &HashMap::new(),
            &mut Vec::new(),
            &mut HashMap::new(),
            &mut Vec::new(),
        )
        .unwrap_err();
        assert_eq!(error.code, "dependencyCycle");
    }
}
