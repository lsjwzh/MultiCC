//! Native migration-page owner. Node supplies only independent worker, HTTP,
//! PROXY socket and atomic notification ports; no page policy lives in the host.
use crate::{host_methods::method, route_response::*};
use napi_derive::napi;

fn snapshot(s: L<'_>) -> Result<L<'_>> {
    let file = s
        .get(c"data")?
        .get(c"progressFile")?
        .coerce_string()?
        .to_string_lossy();
    let state = match std::fs::read_to_string(file) {
        Ok(raw) => s
            .catch(|| call(s.global()?.get(c"JSON")?, c"parse", &[text(s, &raw)?]))?
            .unwrap_or(null(s)?),
        Err(_) => null(s)?,
    };
    let view = call(
        s.get(c"progress")?,
        c"describeMigration",
        &[
            state,
            fields(
                s,
                &[
                    ("statSize", s.get(c"stat")?),
                    ("failure", s.get(c"failure")?),
                ],
            )?,
        ],
    )?;
    if view.get(c"state")?.is_string("running")? {
        let percent = call(
            s.global()?.get(c"Math")?,
            c"max",
            &[s.get(c"floor")?, view.get(c"percent")?],
        )?;
        s.set(c"floor", percent)?;
        view.set(c"percent", percent)?;
    }
    Ok(view)
}
fn value(s: L<'_>, key: &std::ffi::CStr) -> Result<String> {
    Ok(s.get(key)?.coerce_string()?.to_string_lossy())
}
fn gb(s: L<'_>) -> Result<String> {
    let n = num(s, s.explicit_number()? / 1024_f64.powi(3))?;
    Ok(format!(
        "{} GB",
        call(n, c"toFixed", &[num(s, 1.)?])?
            .coerce_string()?
            .to_string_lossy()
    ))
}
fn page(m: L<'_>) -> Result<String> {
    let failed = m.get(c"state")?.is_string("failed")?;
    let detail = if failed {
        let e = m.get(c"error")?;
        if e.get(c"needBytes")?.truthy()? {
            let need = gb(e.get(c"needBytes")?)?;
            let free = gb(e.get(c"freeBytes")?)?;
            format!("磁盘空间不足：升级需要至少 {need} 可用空间，当前只有 {free}。数据没有任何改动；腾出空间后会自动继续。<br>Not enough disk space: the upgrade needs {need} free, {free} available. Nothing was changed; it resumes once space is freed.")
        } else {
            let code = value(e, c"code")?;
            format!("升级未完成（{code}），数据已整体回滚、没有改动。请查看日志。<br>The upgrade did not finish ({code}); nothing was changed. See the log.")
        }
    } else {
        let (zh, en) = match value(m, c"step")?.as_str() {
            "backup" => ("正在备份原数据", "Backing up"),
            "migrate" => ("正在转换任务数据", "Converting task data"),
            "vacuum" => ("正在整理数据文件", "Compacting"),
            _ => ("正在准备升级", "Preparing"),
        };
        let percent = value(m, c"percent")?;
        let elapsed = call(
            m.global()?.get(c"Math")?,
            c"round",
            &[num(m, m.get(c"elapsedMs")?.explicit_number()? / 1000.)?],
        )?
        .coerce_string()?
        .to_string_lossy();
        format!("{zh} {percent}%（已用 {elapsed} 秒）<br>{en} {percent}%")
    };
    let bar = if failed {
        String::new()
    } else {
        format!(
            r#"<div style="background:#eee;border-radius:4px;height:8px"><div style="background:#4f7cff;border-radius:4px;height:8px;width:{}%"></div></div>"#,
            value(m, c"percent")?
        )
    };
    Ok(format!(concat!(
        r#"<!doctype html><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">"#,
        r#"<title>MultiCC</title><noscript><meta http-equiv="refresh" content="5"></noscript>"#,
        "<script>(function tick(){{setTimeout(function(){{fetch('/readyz',{{cache:'no-store'}}).then(function(r){{",
        "return r.json().catch(function(){{return {{}};}}).then(function(b){{if(b.phase==='data-migration'||r.ok)location.reload();else tick();}});",
        "}},tick);}},2000);}})();</script>",
        r#"<body style="font-family:system-ui,sans-serif;max-width:560px;margin:15vh auto;padding:0 20px;color:#222">"#,
        r#"<h2>MultiCC 正在升级任务数据（仅此一次）</h2><p style="color:#666">Upgrading task data (one time only)</p>"#,
        "{}<p>{}</p></body>"
    ), bar, detail))
}
#[napi]
pub fn migration_page_worker(env: Env, ports: Unknown<'_>) -> Result<()> {
    let s = L::new(&env, ports);
    s.set(c"failure", null(s)?)?;
    s.set(c"floor", num(s, 0.)?)?;
    s.set(
        c"progress",
        L::from_raw(
            env.raw(),
            crate::task_store::progress::task_store_progress_api(env)?,
        ),
    )?;
    let stat = method(&env, s, "statSize", 1, 1, |s, a| {
        let path = a[0].coerce_string()?.to_string_lossy();
        num(
            s,
            std::fs::metadata(path)
                .map(|v| v.len() as f64)
                .unwrap_or(0.),
        )
    })?;
    s.set(c"stat", stat)?;
    let handler = method(&env, s, "migrationRequest", 2, 2, |s, a| {
        let m = snapshot(s)?;
        let req = a[0];
        let res = a[1];
        let url = value(req, c"url")?;
        let wants_page = req.get(c"method")?.is_string("GET")?
            && !["/readyz", "/healthz", "/api/", "/ws"]
                .iter()
                .any(|prefix| url.starts_with(prefix))
            && value(req.get(c"headers")?, c"accept")?.contains("text/html");
        call(
            res,
            c"setHeader",
            &[text(s, "Cache-Control")?, text(s, "no-store")?],
        )?;
        call(res, c"setHeader", &[text(s, "Retry-After")?, text(s, "2")?])?;
        let (kind, body) = if wants_page {
            ("text/html; charset=utf-8", text(s, &page(m)?)?)
        } else {
            (
                "application/json",
                call(
                    s.global()?.get(c"JSON")?,
                    c"stringify",
                    &[fields(
                        s,
                        &[
                            ("status", text(s, "not_ready")?),
                            ("phase", text(s, "data-migration")?),
                            ("migration", m),
                        ],
                    )?],
                )?,
            )
        };
        call(
            res,
            c"writeHead",
            &[
                num(s, 503.)?,
                fields(s, &[("Content-Type", text(s, kind)?)])?,
            ],
        )?;
        call(res, c"end", &[body])?;
        s.from_value(&V::Undefined)
    })?;
    let server = call(s.get(c"http")?, c"createServer", &[handler])?;
    s.set(c"server", server)?;
    let ready = method(&env, s, "listening", 0, 0, |s, _| {
        call(s, c"settle", &[num(s, 1.)?])
    })?;
    let error = method(&env, s, "listenError", 0, 0, |s, _| {
        call(s, c"settle", &[num(s, 2.)?])
    })?;
    call(server, c"on", &[text(s, "error")?, error])?;
    let data = s.get(c"data")?;
    if data.get(c"behindGateway")?.truthy()? {
        call(
            s,
            c"listenBehindGateway",
            &[
                server,
                fields(
                    s,
                    &[
                        ("port", data.get(c"port")?),
                        ("logger", s.get(c"logger")?),
                        ("onListening", ready),
                    ],
                )?,
            ],
        )?;
    } else {
        call(
            server,
            c"listen",
            &[data.get(c"port")?, data.get(c"host")?, ready],
        )?;
    }
    let closed = method(&env, s, "closed", 0, 0, |s, _| {
        call(s, c"settle", &[num(s, 3.)?])?;
        call(s.get(c"parentPort")?, c"close", &[])
    })?;
    s.set(c"closed", closed)?;
    let message = method(&env, s, "message", 1, 1, |s, a| {
        let kind = a[0].optional(c"type")?;
        if kind.is_string("failure")? {
            s.set(c"failure", a[0].get(c"failure")?)?;
            s.set(c"floor", num(s, 0.)?)?;
        }
        if kind.is_string("stop")? {
            call(s.get(c"server")?, c"close", &[s.get(c"closed")?])?;
            call(s.get(c"server")?, c"closeAllConnections", &[])?;
        }
        s.from_value(&V::Undefined)
    })?;
    call(
        s.get(c"parentPort")?,
        c"on",
        &[text(s, "message")?, message],
    )?;
    Ok(())
}
