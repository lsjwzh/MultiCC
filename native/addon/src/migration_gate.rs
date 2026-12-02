//! Blocking pre-boot migration. The Rust page owner uses an independent Node transport worker;
//! the normal HTTP host may start only after that worker relinquishes the port.
use crate::{
    host_methods::{arg, function},
    route_response::*,
    task_store,
};
use napi_derive::napi;

#[napi]
pub fn task_migration_page(
    env: Env,
    ports: Unknown<'_>,
    options: Unknown<'_>,
) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let options = L::new(&env, options);
    let file = options.get(c"file")?;
    let port = options.get(c"port")?;
    let host = options.get(c"host")?;
    let behind_gateway = options.get(c"behindGateway")?;
    let global = p.global()?;
    let signal = global
        .get(c"SharedArrayBuffer")?
        .construct(&[num(p, 4.)?])?;
    let view = global.get(c"Int32Array")?.construct(&[signal])?;
    let worker = p.catch(|| {
        let ctor = p.get(c"loadWorker")?.call_plain(&[])?;
        let host = if host.is_string("127.0.0.1")?
            || host.is_string("::1")?
            || host.is_string("localhost")?
        {
            host
        } else {
            text(p, "127.0.0.1")?
        };
        let progress = call(
            text(p, "")?,
            c"concat",
            &[file, text(p, ".migration.json")?],
        )?;
        let data = fields(
            p,
            &[
                ("multiccMigrationPage", flag(p, true)?),
                ("signal", signal),
                ("port", port),
                ("host", host),
                (
                    "behindGateway",
                    if behind_gateway.undefined()? {
                        flag(p, false)?
                    } else {
                        behind_gateway
                    },
                ),
                ("progressFile", progress),
            ],
        )?;
        ctor.construct(&[p.get(c"filename")?, fields(p, &[("workerData", data)])?])
    })?;
    let Some(worker) = worker else {
        return Ok(null(p)?.raw());
    };
    let ignore = function(p, "", 0, 0, |p, _| p.from_value(&V::Undefined))?;
    call(worker, c"on", &[text(p, "error")?, ignore])?;
    let atomics = global.get(c"Atomics")?;
    wait_for_page(atomics, view, 0.)?;
    if call(atomics, c"load", &[view, num(p, 0.)?])?.number()? != 1. {
        call(worker, c"terminate", &[])?;
        return Ok(null(p)?.raw());
    }
    let state = fields(
        p,
        &[("worker", worker), ("view", view), ("atomics", atomics)],
    )?;
    let fail = function(state, "fail", 1, 1, |s, a| {
        let event = fields(s, &[("type", text(s, "failure")?), ("failure", a[0])])?;
        call(s.get(c"worker")?, c"postMessage", &[event])?;
        s.from_value(&V::Undefined)
    })?;
    let stop = function(state, "stop", 0, 0, |s, _| {
        let worker = s.get(c"worker")?;
        call(
            worker,
            c"postMessage",
            &[fields(s, &[("type", text(s, "stop")?)])?],
        )?;
        wait_for_page(s.get(c"atomics")?, s.get(c"view")?, 1.)?;
        call(worker, c"unref", &[])?;
        s.from_value(&V::Undefined)
    })?;
    Ok(fields(p, &[("fail", fail), ("stop", stop)])?.raw())
}

fn wait_for_page<'a>(atomics: L<'a>, view: L<'a>, expected: f64) -> Result<()> {
    call(
        atomics,
        c"wait",
        &[
            view,
            num(view, 0.)?,
            num(view, expected)?,
            num(view, 3000.)?,
        ],
    )?;
    Ok(())
}

#[napi]
pub fn task_migration_gate_at_boot(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let environment = p.get(c"environment")?;
    let paths = call(
        p.get(c"appPaths")?,
        c"createPaths",
        &[fields(
            p,
            &[("dataDir", environment.get(c"MULTICC_DATA_DIR")?)],
        )?],
    )?;
    let file = paths.get(c"taskShellDbFile")?;
    let context = fields(
        p,
        &[("ports", p), ("file", file), ("environment", environment)],
    )?;
    let open = function(context, "openPage", 0, 0, |ctx, _| {
        Ok(ctx
            .catch(|| {
                let p = ctx.get(c"ports")?;
                let environment = ctx.get(c"environment")?;
                let policy = p.get(c"getNetworkPolicy")?.call_plain(&[])?;
                let policy = call(policy, c"resolveNetworkPolicy", &[environment])?;
                let port = policy.get(c"port")?;
                let host = policy.get(c"host")?;
                let gateway = p.get(c"getGateway")?.call_plain(&[])?;
                let file = ctx.get(c"file")?;
                let page = if call(gateway, c"isGatewayChild", &[environment])?.truthy()? {
                    let internal = call(gateway, c"internalPort", &[environment])?;
                    if !internal.truthy()? {
                        return null(ctx);
                    }
                    fields(
                        ctx,
                        &[
                            ("file", file),
                            ("port", internal),
                            ("host", text(ctx, "127.0.0.1")?),
                            ("behindGateway", flag(ctx, true)?),
                        ],
                    )?
                } else {
                    fields(ctx, &[("file", file), ("port", port), ("host", host)])?
                };
                p.get(c"startPage")?.call_plain(&[page])
            })?
            .unwrap_or(null(ctx)?))
    })?;
    let options = fields(
        p,
        &[
            ("file", file),
            ("logger", p.get(c"logger")?),
            ("openPage", open),
        ],
    )?;
    task_migration_gate(env, arg(options)?, true)
}

#[napi]
pub fn task_migration_gate(
    env: Env,
    options: Unknown<'_>,
    system: bool,
) -> Result<sys::napi_value> {
    let opts = L::new(&env, options);
    let file = opts.get(c"file")?;
    let path = file.coerce_string()?.to_string_lossy();
    let addon = opts.get(c"addon")?;
    let pending = if system {
        task_store::task_store_migration_pending(path.clone())
    } else {
        addon.optional(c"taskStoreMigrationPending")?.kind()? == sys::ValueType::napi_function
            && call(addon, c"taskStoreMigrationPending", &[file])?.truthy()?
    };
    if !pending {
        let _ = std::fs::remove_file(format!("{path}.migration.json"));
        return Ok(fields(opts, &[("migrated", flag(opts, false)?)])?.raw());
    }
    let logger = opts.get(c"logger")?;
    call(
        logger,
        c"info",
        &[text(
            opts,
            "[multicc] 正在把任务数据升级到 v2（仅此一次，期间端口只提供升级进度）",
        )?],
    )?;
    let page = opts.get(c"openPage")?.call_plain(&[fields(
        opts,
        &[
            ("file", file),
            ("port", opts.get(c"port")?),
            ("host", opts.get(c"host")?),
        ],
    )?])?;
    let sleep = |ms: u64| -> Result<()> {
        let sleeper = opts.get(c"sleep")?;
        if sleeper.undefined()? {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        } else {
            sleeper.call_plain(&[num(opts, ms as f64)?])?;
        }
        Ok(())
    };
    loop {
        let migrated = (|| -> Result<L<'_>> {
            let json = if system {
                text(opts, &task_store::migrate_task_store(path.clone())?)?
            } else {
                call(addon, c"migrateTaskStore", &[file])?
            };
            let report = call(opts.global()?.get(c"JSON")?, c"parse", &[json])?;
            call(
                logger,
                c"info",
                &[text(opts, "[multicc] 任务仓储已升级到 v2")?, report],
            )?;
            if !page.nullish()? {
                call(page, c"stop", &[])?;
            }
            fields(opts, &[("migrated", flag(opts, true)?), ("report", report)])
        })();
        let error = match migrated {
            Ok(report) => return Ok(report.raw()),
            Err(error) => error,
        };
        let cause = match opts.exception_value()? {
            Some(e) => e,
            None => opts
                .global()?
                .get(c"Error")?
                .construct(&[text(opts, &error.reason)?])?,
        };
        let message = cause.optional(c"message")?;
        let detail = string(if message.truthy()? { message } else { cause })?
            .coerce_string()?
            .to_string_lossy();
        let retry = detail.contains("task_store_migration_needs_space");
        let suffix = if retry {
            "；腾出磁盘空间后 30 秒内自动重试"
        } else {
            ""
        };
        call(
            logger,
            c"error",
            &[text(
                opts,
                &format!(
                    "[multicc] 任务数据升级未完成，数据没有改动：{}{suffix}",
                    message.coerce_string()?.to_string_lossy()
                ),
            )?],
        )?;
        if !page.nullish()? {
            call(
                page,
                c"fail",
                &[fields(
                    opts,
                    &[("error", message), ("retrying", flag(opts, retry)?)],
                )?],
            )?;
        }
        if !retry {
            loop {
                sleep(3600000)?;
            }
        }
        sleep(30000)?;
        if !page.nullish()? {
            call(page, c"fail", &[null(opts)?])?;
        }
    }
}
