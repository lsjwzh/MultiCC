//! Async OS snapshots and native stop owner, with synchronous identity helpers for injected facts.
use crate::{chat_file_work as work, host_api::*};
use multicc_core::server_processes as model;
use napi_derive::napi;
use serde_json::json;
fn io<T>(v: std::io::Result<T>) -> Result<T> {
    v.map_err(|e| napi::Error::from_reason(e.to_string()))
}
fn current(p: L<'_>) -> Result<u32> {
    Ok(p.get(c"process")?.get(c"pid")?.number()? as u32)
}
fn row(v: L<'_>) -> Result<model::Record> {
    Ok(model::Record {
        pid: v.get(c"pid")?.number()? as u32,
        ppid: v.get(c"ppid")?.number()? as u32,
        born: fold_string(v.get(c"born")?)?,
        command: fold_string(v.get(c"command")?)?,
    })
}
fn config(v: L<'_>) -> Result<model::Config> {
    Ok(model::Config {
        root_dir: fold_string(v.get(c"rootDir")?)?,
        entry: fold_string(v.get(c"entry")?)?,
        exec_path: fold_string(v.get(c"execPath")?)?,
    })
}
fn cwd<'a>(callback: L<'a>, record: L<'a>) -> Result<Option<String>> {
    if callable(callback)? {
        let v = callback.call_plain(&[record.get(c"pid")?])?;
        Ok(if v.nullish()? {
            None
        } else {
            Some(fold_string(v)?)
        })
    } else {
        Ok(model::cwd(record.get(c"pid")?.number()? as u32))
    }
}
fn same<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].truthy()? || !a[1].truthy()? {
        return flag(p, false);
    }
    for key in [c"pid", c"born", c"command"] {
        if !a[0].get(key)?.equals(a[1].get(key)?)? {
            return flag(p, false);
        }
    }
    flag(p, true)
}
fn descendants<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let table = a[0];
    let roots = a[1];
    let excluded = if a[2].undefined()? {
        let set = p.global()?.get(c"Set")?.construct(&[])?;
        call(set, c"add", &[p.get(c"process")?.get(c"pid")?])?;
        set
    } else {
        a[2]
    };
    let selected = p.global()?.get(c"Map")?.construct(&[])?;
    roots.for_each(|r| {
        call(selected, c"set", &[r.get(c"pid")?, r])?;
        Ok(())
    })?;
    loop {
        let mut changed = false;
        table.for_each(|r| {
            let pid = r.get(c"pid")?;
            if !call(excluded, c"has", &[pid])?.truthy()?
                && call(selected, c"has", &[r.get(c"ppid")?])?.truthy()?
                && !call(selected, c"has", &[pid])?.truthy()?
            {
                call(selected, c"set", &[pid, r])?;
                changed = true;
            }
            Ok(())
        })?;
        if !changed {
            break;
        }
    }
    excluded.for_each(|pid| {
        call(selected, c"delete", &[pid])?;
        Ok(())
    })?;
    Ok(selected)
}
fn ancestors<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let excluded = p.global()?.get(c"Set")?.construct(&[])?;
    let servers = p.global()?.get(c"Set")?.construct(&[])?;
    a[1].for_each(|r| {
        call(servers, c"add", &[r.get(c"pid")?])?;
        Ok(())
    })?;
    let mut pid = p.get(c"process")?.get(c"pid")?;
    while pid.number()? > 1.
        && !call(servers, c"has", &[pid])?.truthy()?
        && !call(excluded, c"has", &[pid])?.truthy()?
    {
        call(excluded, c"add", &[pid])?;
        let mut parent = num(p, 0.)?;
        a[0].for_each_while(|r| {
            if r.get(c"pid")?.equals(pid)? {
                parent = fallback(r.get(c"ppid")?, V::Number(0.))?;
                return Ok(false);
            }
            Ok(true)
        })?;
        pid = parent;
    }
    Ok(excluded)
}
fn is_server<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = row(a[0])?;
    let c = config(a[1])?;
    let pid = current(p)?;
    let dir = if model::server_needs_cwd(&r, &c, pid) {
        cwd(a[2], a[0])?
    } else {
        None
    };
    if model::gateway(&r, &c, pid, dir.as_deref()) {
        return flag(p, true);
    }
    if !model::server(&r, &c, pid, dir.as_deref(), None) {
        return flag(p, false);
    }
    let table = a[3];
    let mut parent = None;
    if table.truthy()? {
        table.for_each_while(|v| {
            if v.get(c"pid")?.equals(a[0].get(c"ppid")?)? {
                let parent_row = row(v)?;
                let parent_dir = if model::gateway_needs_cwd(&parent_row, pid) {
                    cwd(a[2], v)?
                } else {
                    None
                };
                parent = Some((parent_row, parent_dir));
                return Ok(false);
            }
            Ok(true)
        })?;
    }
    flag(
        p,
        model::server(
            &r,
            &c,
            pid,
            dir.as_deref(),
            parent.as_ref().map(|(p, d)| (p, d.as_deref())),
        ),
    )
}
fn table<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    work::run(p, || Ok(json!(io(model::table())?)))
}
fn stop<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let c = config(a[0])?;
    let opts = default_object(a[1])?;
    let pid = current(p)?;
    let grace = with_default(opts.get(c"graceMs")?, num(p, 65000.)?)?
        .number()?
        .max(0.) as u64;
    let logger = with_default(opts.get(c"log")?, p.global()?.get(c"console")?.get(c"log")?)?;
    let result = work::run(p, move || {
        Ok(json!(io(model::stop(
            &c,
            pid,
            std::time::Duration::from_millis(grace)
        ))?))
    })?;
    then(result, logger, |logger, a| {
        a[0].for_each(|line| {
            logger.call_plain(&[line])?;
            Ok(())
        })?;
        undef(logger)
    })
}
fn cli<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let argv = work::data(a[0])?;
    let argv = argv.as_array().cloned().unwrap_or_default();
    let pid = current(p)?;
    let exec = fold_string(p.get(c"process")?.get(c"execPath")?)?;
    work::run(p, move || {
        let arg = |i: usize| argv.get(i).and_then(|v| v.as_str()).unwrap_or("");
        let c = io(model::root_config(std::path::Path::new(arg(1)), exec))?;
        let result = match arg(0) {
            "list" => {
                let snapshot = io(model::table())?;
                json!({"exitCode":0,"stdout":model::servers(&snapshot,&c,pid).iter().map(|r|format!("{}\n",r.pid)).collect::<String>()})
            }
            "owner" => {
                let target = arg(2).parse::<u32>().unwrap_or(0);
                let owner = io(model::table())?.into_iter().find(|r| r.pid == target);
                match owner {
                    Some(r) => {
                        json!({"exitCode":0,"stdout":format!("{}\n",serde_json::to_string(&r).unwrap())})
                    }
                    None => json!({"exitCode":1,"stdout":""}),
                }
            }
            "lock-alive" => {
                let owner = std::fs::read(
                    std::path::Path::new(&c.root_dir).join("logs/restart.lock/owner.json"),
                )
                .ok()
                .and_then(|v| serde_json::from_slice::<model::Record>(&v).ok());
                let alive = owner.is_some_and(|r| {
                    model::table()
                        .ok()
                        .is_some_and(|rows| rows.iter().any(|n| model::same(&r, n)))
                });
                json!({"exitCode":if alive{0}else{1},"stdout":""})
            }
            "stop" => match model::stop(&c, pid, std::time::Duration::from_millis(65000)) {
                Ok(lines) => json!({"exitCode":0,"stdout":format!("{}\n",lines.join("\n"))}),
                Err(e) => json!({"exitCode":1,"stderr":format!("{}\n",e)}),
            },
            _ => json!({"exitCode":1,"stderr":"Expected list or stop\n"}),
        };
        Ok(result)
    })
}
#[napi]
pub fn server_processes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("processTable", 0, 0, table),
            ("sameProcess", 2, 2, same),
            ("descendants", 2, 3, descendants),
            ("protectedAncestors", 2, 2, ancestors),
            ("isServer", 2, 4, is_server),
            ("isGatewayRoot", 2, 3, |p, a| {
                let r = row(a[0])?;
                let pid = current(p)?;
                if !model::gateway_needs_cwd(&r, pid) {
                    return flag(p, false);
                }
                flag(
                    p,
                    model::gateway(&r, &config(a[1])?, pid, cwd(a[2], a[0])?.as_deref()),
                )
            }),
            ("isPendingRestarter", 2, 2, |p, a| {
                flag(
                    p,
                    model::restarter(&row(a[0])?, &config(a[1])?, current(p)?),
                )
            }),
            ("stopServers", 1, 2, stop),
            ("runCli", 1, 1, cli),
        ],
    )?
    .raw())
}
