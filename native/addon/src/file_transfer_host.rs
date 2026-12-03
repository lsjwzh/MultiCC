//! Resolve a directory against live session state and return the raw entries for
//! the gateway. Node supplies its path/ICU semantics and asynchronous filesystem.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const HOST_PATH: &str = "/api/__host/file-transfer";
const ACTIVE_SESSION: (&CStr, &CStr) = (c"getActiveSession", c"sessions");
const PERSISTED_SESSION: (&CStr, &CStr) = (c"getPersistedSession", c"persistedSessions");

fn create_handler<'a>(ports: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    if !object(deps)? || deps.nullish()? {
        return Err(ports.type_error("[file-transfer-host] dependencies are required"));
    }
    for key in [c"fs", c"path", c"os"] {
        if !deps.get(key)?.truthy()? {
            return Err(
                ports.type_error("[file-transfer-host] filesystem dependencies are required")
            );
        }
    }
    for (key, table) in [ACTIVE_SESSION, PERSISTED_SESSION] {
        let table = deps.get(table)?;
        let reader = if table.undefined()? {
            deps.get(key)?
        } else {
            table.optional(c"get")?
        };
        if !callable(reader)? {
            return Err(ports.type_error(&format!(
                "[file-transfer-host] dependency missing: {}",
                key.to_string_lossy()
            )));
        }
    }
    let state = fields(ports, &[("deps", deps), ("nativeFs", ports.get(c"fs")?)])?;
    function(state, "handle", 1, 1, |s, a| {
        async_result(s, || handle(s, a[0]))
    })
}

fn lookup<'a>(deps: L<'a>, (key, table): (&CStr, &CStr), session: L<'a>) -> Result<L<'a>> {
    let table = deps.get(table)?;
    if table.undefined()? {
        call(deps, key, &[session])
    } else {
        call(table, c"get", &[session])
    }
}

fn directory<'a>(deps: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let trim = |v| call(or(v, text(body, "")?)?, c"trim", &[]);
    let mut dir = trim(body.get(c"path")?)?;
    let session = trim(body.get(c"session")?)?;
    let home = || call(deps.get(c"os")?, c"homedir", &[]);
    if !dir.truthy()? {
        if session.truthy()? {
            let active = lookup(deps, ACTIVE_SESSION, session)?;
            let persisted = lookup(deps, PERSISTED_SESSION, session)?;
            dir = active.optional(c"cwd")?;
            if !dir.truthy()? {
                dir = persisted.optional(c"cwd")?;
            }
        }
        if !dir.truthy()? {
            dir = home()?;
        }
    }
    let path = deps.get(c"path")?;
    if dir.is_string("~")? {
        dir = home()?;
    } else if call(dir, c"startsWith", &[text(dir, "~/")?])?.truthy()?
        || call(dir, c"startsWith", &[text(dir, "~\\")?])?.truthy()?
    {
        dir = call(path, c"join", &[home()?, slice(dir, 2., None)?])?;
    }
    call(path, c"resolve", &[dir])
}

fn entry<'a>(s: L<'a>, item: L<'a>) -> Result<L<'a>> {
    let name = item.get(c"name")?;
    let full = call(s.get(c"path")?, c"join", &[s.get(c"dir")?, name])?;
    let dir = call(item, c"isDirectory", &[])?;
    let record = fields(
        s,
        &[
            ("name", name),
            ("isDir", dir),
            ("path", full),
            ("size", null(s)?),
        ],
    )?;
    if dir.truthy()? {
        return Ok(record);
    }
    let fs = s.get(c"fs")?;
    if s.get(c"async")?.truthy()? {
        let stat = invoke(fs, c"stat", &[full])?;
        let assign = function(record, "assignSize", 1, 1, |r, a| {
            r.set(c"size", a[0].get(c"size")?)?;
            Ok(r)
        })?;
        return call(
            stat,
            c"then",
            &[assign, function(record, "unreadable", 0, 0, constant)?],
        );
    }
    if let Some(size) = fs.catch(|| call(fs, c"statSync", &[full])?.get(c"size"))? {
        record.set(c"size", size)?;
    }
    Ok(record)
}

fn order<'a>(s: L<'a>, records: L<'a>) -> Result<L<'a>> {
    let cmp = function(s, "compareEntries", 2, 2, |s, a| {
        let first_dir = a[0].get(c"isDir")?.truthy()?;
        let second_dir = a[1].get(c"isDir")?.truthy()?;
        if first_dir != second_dir {
            return num(s, if first_dir { -1. } else { 1. });
        }
        call(a[0].get(c"name")?, c"localeCompare", &[a[1].get(c"name")?])
    })?;
    call(records, c"sort", &[cmp])?;
    fields(
        s,
        &[
            ("ok", flag(s, true)?),
            ("dir", s.get(c"dir")?),
            ("entries", records),
        ],
    )
}

fn assemble<'a>(s: L<'a>, entries: L<'a>) -> Result<L<'a>> {
    let records = array(s)?;
    entries.for_each(|item| push(records, entry(s, item)?))?;
    if s.get(c"async")?.truthy()? {
        then(all(records)?, s, |s, a| order(s, a[0]))
    } else {
        order(s, records)
    }
}

fn handle<'a>(s: L<'a>, body: L<'a>) -> Result<L<'a>> {
    if !body.truthy()? || !body.get(c"op")?.is_string("files")? {
        return fields(s, &[("ok", flag(s, false)?)]);
    }
    let deps = s.get(c"deps")?;
    let dir = directory(deps, body)?;
    let listing = async_result(s, || {
        let fs = deps.get(c"fs")?;
        let asynchronous = fs.equals(s.get(c"nativeFs")?)?;
        let io = if asynchronous {
            fs.get(c"promises")?
        } else {
            fs
        };
        let state = fields(
            s,
            &[
                ("dir", dir),
                ("fs", io),
                ("path", deps.get(c"path")?),
                ("async", flag(s, asynchronous)?),
            ],
        )?;
        let options = fields(s, &[("withFileTypes", flag(s, true)?)])?;
        if asynchronous {
            then(call(io, c"readdir", &[dir, options])?, state, |s, a| {
                assemble(s, a[0])
            })
        } else {
            assemble(state, call(io, c"readdirSync", &[dir, options])?)
        }
    })?;
    recover(listing, s, |s, a| {
        fields(
            s,
            &[("ok", flag(s, false)?), ("message", a[0].get(c"message")?)],
        )
    })
}

fn mount<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    if !callable(app.optional(c"post")?)? {
        return Err(ports.type_error("[file-transfer-host] Express-compatible app is required"));
    }
    let deps = default_object(a[1])?;
    let local = default_function(ports, deps.get(c"isLocal")?, ports.get(c"isLocal")?)?;
    let state = fields(
        ports,
        &[("local", local), ("handle", create_handler(ports, deps)?)],
    )?;
    let route = function(state, "fileTransfer", 2, 2, |s, a| {
        let res = a[1];
        if !s.get(c"local")?.call_plain(&[a[0]])?.truthy()? {
            return error(res, 404, "not found", false);
        }
        let pending = s.get(c"handle")?.call_plain(&[a[0].get(c"body")?])?;
        let ok = function(res, "respond", 1, 1, |res, a| send(res, None, a[0]))?;
        let fail = function(res, "reject", 1, 1, |res, a| {
            let detail = string(or(a[0].optional(c"message")?, a[0])?)?;
            send(
                res,
                Some(500),
                fields(
                    res,
                    &[
                        ("error", text(res, "file transfer failed")?),
                        ("detail", detail),
                    ],
                )?,
            )
        })?;
        call(pending, c"then", &[ok, fail])
    })?;
    call(app, c"post", &[text(app, HOST_PATH)?, route])?;
    undef(ports)
}

#[napi]
pub fn file_transfer_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("createFileTransferHost", 1, 1, |p, a| {
                create_handler(p, a[0])
            }),
            ("mountFileTransferHostRoute", 1, 2, mount),
        ],
    )?;
    out.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(out.raw())
}
