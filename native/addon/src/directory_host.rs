//! Live directory repository and session effects for the gateway's private host port.
mod git_readiness;
mod operations;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
const HOST_PATH: &str = "/api/__host/directory";

#[napi]
pub fn host_directory_git_port(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let push = p.get(c"gitPush")?;
    let run = p.get(c"run")?;
    let api = methods(
        push,
        &[
            ("pushState", 3, |push, a| {
                call(push, c"directoryPushState", a)
            }),
            ("push", 2, |push, a| call(push, c"pushDirectory", a)),
            ("invalidatePushCache", 2, |push, a| {
                call(push, c"invalidate", a)
            }),
        ],
    )?;
    let status = function(run, "statusPorcelain", 1, 1, |run, a| {
        let args = run.from_value(&V::Array(vec![V::from("status"), V::from("--porcelain")]))?;
        run.call_plain(&[a[0], args, fields(run, &[("raw", flag(run, true)?)])?])
    })?;
    let stage = function(run, "stageAll", 1, 1, |run, a| {
        let args = run.from_value(&V::Array(vec![V::from("add"), V::from("-A")]))?;
        run.call_plain(&[a[0], args])
    })?;
    let commit = function(run, "commit", 2, 2, |run, a| {
        let args = run.from_value(&V::Array(vec![V::from("commit"), V::from("-m")]))?;
        args.set_element(2, a[1])?;
        run.call_plain(&[a[0], args])
    })?;
    api.set(c"statusPorcelain", status)?;
    api.set(c"stageAll", stage)?;
    api.set(c"commit", commit)?;
    for name in [c"baseBranch", c"ensureReady", c"unmarkReady"] {
        api.set(name, p.get(name)?)?;
    }
    Ok(api.raw())
}

#[napi]
pub fn host_directory_fs_port(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let fs = p.get(c"fs")?;
    let api = methods(
        fs,
        &[
            ("exists", 1, |fs, a| call(fs, c"existsSync", a)),
            ("isDirectory", 1, |fs, a| {
                Ok(fs
                    .catch(|| call(call(fs, c"statSync", a)?, c"isDirectory", &[]))?
                    .unwrap_or(flag(fs, false)?))
            }),
            ("mkdirp", 1, |fs, a| {
                call(
                    fs,
                    c"mkdirSync",
                    &[a[0], fields(fs, &[("recursive", flag(fs, true)?)])?],
                )?;
                undef(fs)
            }),
            ("readDirents", 1, |fs, a| {
                let entries = call(
                    fs.get(c"promises")?,
                    c"readdir",
                    &[a[0], fields(fs, &[("withFileTypes", flag(fs, true)?)])?],
                )?;
                then(entries, fs, |fs, a| {
                    let project = function(fs, "projectDirent", 1, 1, |fs, a| {
                        let entry = a[0];
                        fields(
                            fs,
                            &[
                                ("name", entry.get(c"name")?),
                                ("isDirectory", call(entry, c"isDirectory", &[])?),
                                ("isSymbolicLink", call(entry, c"isSymbolicLink", &[])?),
                            ],
                        )
                    })?;
                    call(a[0], c"map", &[project])
                })
            }),
            ("writeFileExclusive", 2, |fs, a| {
                let options = fields(fs, &[("flag", text(fs, "wx")?)])?;
                match call(fs, c"writeFileSync", &[a[0], a[1], options]) {
                    Ok(_) => flag(fs, true),
                    Err(error) => match fs.exception_value()? {
                        Some(cause) if cause.get(c"code")?.is_string("EEXIST")? => flag(fs, false),
                        Some(cause) => Err(cause.throw_error()),
                        None => Err(error),
                    },
                }
            }),
        ],
    )?;
    api.set(c"homedir", p.get(c"homedir")?)?;
    api.set(c"sampleRoot", p.get(c"sampleRoot")?)?;
    Ok(api.raw())
}

fn host<'a>(s: L<'a>, owner: &CStr, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(owner)?, method, args)
}
fn one<'a>(p: L<'a>, key: &str, value: L<'a>) -> Result<L<'a>> {
    fields(p, &[(key, value)])
}
fn empty(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[])
}
fn found<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    host(s, c"repo", c"get", &[string(id)?])
}
fn missing(s: L<'_>) -> Result<L<'_>> {
    one(s, "error", text(s, "directory not found")?)
}
fn message<'a>(s: L<'a>, err: napi::Error) -> Result<L<'a>> {
    match s.exception_value()? {
        Some(e) => e.get(c"message"),
        None => text(s, &err.reason),
    }
}
fn caught<'a>(s: L<'a>, op: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    match op() {
        Ok(v) => Ok(v),
        Err(e) => one(s, "error", message(s, e)?),
    }
}
fn capture_async<'a>(s: L<'a>, op: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    recover(async_result(s, op)?, s, |s, a| {
        one(s, "error", a[0].get(c"message")?)
    })
}
fn list_ids(s: L<'_>) -> Result<L<'_>> {
    let dirs = host(s, c"repo", c"list", &[])?;
    one(
        s,
        "ids",
        call(
            dirs,
            c"map",
            &[function(s, "id", 1, 1, |_, a| a[0].get(c"id"))?],
        )?,
    )
}
fn browse_facts<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let path = s.get(c"ports")?.get(c"path")?;
    let val =
        if input.nullish()? || input.is_false()? || input.is_number(0.)? || input.is_string("")? {
            text(s, "")?
        } else if input.is_array()? {
            call(input, c"join", &[text(s, ",")?])?
        } else {
            string(input)?
        };
    let mut raw = call(val, c"trim", &[])?;
    let name = fold_string(raw)?;
    if name == "~" || name.starts_with("~/") || name.starts_with("~\\") {
        raw = call(
            path,
            c"join",
            &[
                host(s, c"fsPort", c"homedir", &[])?,
                call(raw, c"slice", &[num(s, 1.)?])?,
            ],
        )?;
    }
    let home = host(s, c"fsPort", c"homedir", &[])?;
    let mut base_dir = flag(s, false)?;
    let mut parent_dir = base_dir;
    let mut prefix = text(s, "")?;
    let base = if !raw.truthy()? {
        base_dir = flag(s, true)?;
        home
    } else if host(s, c"fsPort", c"isDirectory", &[raw])?.truthy()? {
        base_dir = flag(s, true)?;
        raw
    } else {
        let dir = call(path, c"dirname", &[raw])?;
        prefix = call(call(path, c"basename", &[raw])?, c"toLowerCase", &[])?;
        parent_dir = host(s, c"fsPort", c"isDirectory", &[dir])?;
        dir
    };
    let parent = if (base_dir.truthy()? || parent_dir.truthy()?)
        && !base.equals(call(path, c"parse", &[base])?.get(c"root")?)?
    {
        call(path, c"dirname", &[base])?
    } else {
        null(s)?
    };
    fields(
        s,
        &[
            ("base", base),
            ("prefix", prefix),
            ("baseIsDir", base_dir),
            ("parentIsDir", parent_dir),
            ("parent", parent),
            ("realBase", host(s, c"helpers", c"realPathOf", &[base])?),
            ("realHome", host(s, c"helpers", c"realPathOf", &[home])?),
        ],
    )
}
fn browse_error<'a>(s: L<'a>, message: L<'a>) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("error", message),
            ("entries", array(s)?),
            ("order", array(s)?),
        ],
    )
}

fn browse_read<'a>(s: L<'a>, base: L<'a>) -> Result<L<'a>> {
    let entries = match host(s, c"fsPort", c"readDirents", &[string(base)?]) {
        Ok(v) => v,
        Err(e) => return browse_error(s, message(s, e)?),
    };
    let ctx = fields(s, &[("s", s), ("base", base)])?;
    let project = function(ctx, "projectDirectoryEntries", 1, 1, |ctx, a| {
        browse_entries(ctx, a[0])
    })?;
    let failed = function(s, "directoryReadFailed", 1, 1, |s, a| {
        browse_error(s, a[0].get(c"message")?)
    })?;
    call(resolved(entries)?, c"then", &[project, failed])
}

fn browse_entries<'a>(ctx: L<'a>, entries: L<'a>) -> Result<L<'a>> {
    let s = ctx.get(c"s")?;
    let map = function(ctx, "dirent", 1, 1, |ctx, a| {
        let s = ctx.get(c"s")?;
        let e = a[0];
        let name = e.get(c"name")?;
        let dest = call(
            s.get(c"ports")?.get(c"path")?,
            c"join",
            &[string(ctx.get(c"base")?)?, name],
        )?;
        let dir = e.get(c"isDirectory")?;
        let link = e.get(c"isSymbolicLink")?.is_true()?;
        fields(
            s,
            &[
                ("name", name),
                ("path", dest),
                ("isDirectory", flag(s, dir.is_true()?)?),
                ("isSymbolicLink", flag(s, link)?),
                (
                    "targetIsDirectory",
                    if !dir.truthy()? && link {
                        host(s, c"fsPort", c"isDirectory", &[dest])?
                    } else {
                        flag(s, false)?
                    },
                ),
            ],
        )
    })?;
    let entries = call(entries, c"map", &[map])?;
    let indices = call(
        entries,
        c"map",
        &[function(s, "index", 2, 2, |_, a| Ok(a[1]))?],
    )?;
    let order = call(
        indices,
        c"sort",
        &[function(entries, "compare", 2, 2, |entries, a| {
            call(
                entries.get_key(a[0])?.get(c"name")?,
                c"localeCompare",
                &[entries.get_key(a[1])?.get(c"name")?],
            )
        })?],
    )?;
    fields(s, &[("entries", entries), ("order", order)])
}
fn seed<'a>(s: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    let ctx = fields(s, &[("s", s), ("dir", dir)])?;
    let result = async_result(s, || host(s, c"sessions", c"seedCommander", &[dir]))?;
    recover(result, ctx, |ctx, a| {
        let log = ctx.get(c"s")?.get(c"logger")?;
        let warn = log.get(c"warn")?;
        if !warn.nullish()? {
            warn.call(
                log,
                &[text(
                    ctx,
                    &format!(
                        "[multicc] seed commander session error for dir {}: {}",
                        fold_string(ctx.get(c"dir")?.get(c"id")?)?,
                        fold_string(a[0].get(c"message")?)?
                    ),
                )?],
            )?;
        }
        undef(ctx)
    })
}
fn failure<'a>(s: L<'a>, msg: L<'a>) -> Result<L<'a>> {
    fields(s, &[("ok", flag(s, false)?), ("message", msg)])
}
fn success<'a>(s: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    fields(s, &[("ok", flag(s, true)?), ("data", dir)])
}
fn register_default<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let path = host(
        s,
        c"helpers",
        c"resolveCwd",
        &[
            host(s, c"fsPort", c"homedir", &[])?,
            call(string(input.get(c"path")?)?, c"trim", &[])?,
        ],
    )?;
    if host(s, c"helpers", c"isHomeOrAbove", &[path])?.truthy()? {
        return failure(s, text(s, "不允许选择 $HOME 或更高层目录")?);
    }
    let existing = host(s, c"repo", c"findByPath", &[path])?;
    if existing.truthy()? {
        return success(s, existing);
    }
    if let Err(e) = (|| -> Result<()> {
        if !host(s, c"fsPort", c"exists", &[path])?.truthy()? {
            host(s, c"fsPort", c"mkdirp", &[path])?;
        }
        Ok(())
    })() {
        return failure(
            s,
            text(
                s,
                &format!("无法创建目录: {}", fold_string(message(s, e)?)?),
            )?,
        );
    }
    let dir = fields(
        s,
        &[
            ("id", s.get(c"newId")?.call_plain(&[])?),
            ("name", call(string(input.get(c"name")?)?, c"trim", &[])?),
            ("path", path),
            (
                "createdAt",
                call(
                    s.global()?.get(c"Date")?.construct(&[])?,
                    c"toISOString",
                    &[],
                )?,
            ),
        ],
    )?;
    host(s, c"repo", c"add", &[dir])?;
    let ctx = fields(s, &[("s", s), ("dir", dir)])?;
    then(host(s, c"git", c"ensureReady", &[dir])?, ctx, |ctx, a| {
        let s = ctx.get(c"s")?;
        let dir = ctx.get(c"dir")?;
        let ready = a[0];
        if !ready.truthy()? || !ready.get(c"ok")?.truthy()? {
            host(s, c"repo", c"remove", &[dir.get(c"id")?])?;
            let reason = if ready.truthy()? {
                ready.get(c"reason")?
            } else {
                ready
            };
            return failure(s, host(s, c"helpers", c"friendlyDirReason", &[reason])?);
        }
        if let Err(e) = host(s, c"repo", c"save", &[]) {
            return failure(s, message(s, e)?);
        }
        then(seed(s, dir)?, dir, |dir, _| success(dir, dir))
    })
}
fn handler<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let req = a[0];
    let res = a[1];
    let local = s.get(c"deps")?.get(c"isLocal")?;
    let local = if callable(local)? {
        local
    } else {
        s.get(c"ports")?.get(c"isLocal")?
    };
    if !local.call_plain(&[req])?.truthy()? {
        return error(res, 404, "not found", false);
    }
    let body = req.get(c"body")?;
    let body = if object(body)? && !body.is_array()? {
        body
    } else {
        empty(s)?
    };
    let ctx = fields(s, &[("s", s), ("body", body), ("res", res)])?;
    let run = then(undef(s)?, ctx, |ctx, _| {
        operations::invoke(ctx.get(c"s")?, ctx.get(c"body")?)
    })?;
    call(
        run,
        c"then",
        &[
            function(ctx, "sendResult", 1, 1, |ctx, a| {
                let s = ctx.get(c"s")?;
                let res = ctx.get(c"res")?;
                if a[0].equals(s.get(c"unknown")?)? {
                    return error(res, 400, "unknown host operation", false);
                }
                let v = if a[0].undefined()? { null(s)? } else { a[0] };
                call(
                    res,
                    c"json",
                    &[fields(s, &[("ok", flag(s, true)?), ("value", v)])?],
                )
            })?,
            function(ctx, "sendError", 1, 1, |ctx, a| {
                let logger = ctx.get(c"s")?.get(c"logger")?;
                let err = logger.optional(c"error")?;
                if !err.nullish()? {
                    err.call(
                        logger,
                        &[
                            text(ctx, "[directory-host] operation failed")?,
                            ctx.get(c"body")?.get(c"op")?,
                            a[0],
                        ],
                    )?;
                }
                error(ctx.get(c"res")?, 500, "host operation failed", false)
            })?,
        ],
    )
}
fn mount<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        a[0],
        c"post",
        &[
            text(s, HOST_PATH)?,
            function(s, "directoryHost", 2, 2, handler)?,
        ],
    )?;
    undef(s)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let s = pick(
        d,
        &[
            c"repo",
            c"git",
            c"sessions",
            c"events",
            c"fsPort",
            c"helpers",
            c"tx",
            c"uiLayout",
        ],
    )?;
    s.set(c"deps", d)?;
    s.set(c"ports", p)?;
    s.set(c"unknown", p.get(c"unknown")?)?;
    let logger = d.get(c"logger")?;
    s.set(
        c"logger",
        if logger.truthy()? {
            logger
        } else {
            p.global()?.get(c"console")?
        },
    )?;
    let id = d.get(c"newId")?;
    s.set(c"newId", if callable(id)? { id } else { p.get(c"uuid")? })?;
    methods(
        s,
        &[
            ("invoke", 1, |s, a| {
                async_result(s, || operations::invoke(s, a[0]))
            }),
            ("mount", 1, mount),
            ("registerDefaultDirectory", 1, |s, a| {
                async_result(s, || register_default(s, a[0]))
            }),
        ],
    )
}
#[napi]
pub fn directory_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createDirectoryHost", 0, 1, create),
            ("mountDirectoryHostRoute", 1, 2, |p, a| {
                call(create(p, &mut [a[1]])?, c"mount", &[a[0]])
            }),
            ("createDirectoryModule", 1, 1, |p, a| {
                call(p.get(c"native")?, c"directoryModule", &[a[0], p])
            }),
            ("createUiLayoutStore", 1, 1, |p, a| {
                call(
                    p.get(c"native")?,
                    c"directoryLayoutStore",
                    &[a[0], p.get(c"stateStore")?],
                )
            }),
        ],
    )?;
    p.set(c"createDirectoryHost", api.get(c"createDirectoryHost")?)?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(api.raw())
}
