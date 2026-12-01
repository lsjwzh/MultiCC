//! Message corpus policy and resumable sync live in Rust. Injected fs, Buffer,
//! crypto and history/index callbacks retain Node error identity and positional
//! reads. Remove these host ports when callers retire their injectable Node APIs.
mod stream;
mod sweep;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
const SCOPE: &str = "message";
const TAIL: &str = "message-tail";
const BLOCK: f64 = 524288.;
fn n(p: L<'_>, key: &CStr) -> Result<f64> {
    p.get(key)?.number()
}
fn add<'a>(a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let a = if object(a)? || callable(a)? {
        a.number_hint_primitive()?
    } else {
        a
    };
    let b = if object(b)? || callable(b)? {
        b.number_hint_primitive()?
    } else {
        b
    };
    if a.kind()? == sys::ValueType::napi_string || b.kind()? == sys::ValueType::napi_string {
        call(string(a)?, c"concat", &[b])
    } else {
        num(a, a.number()? + b.number()?)
    }
}
fn push<'a>(p: L<'a>, v: L<'a>) -> Result<()> {
    call(p, c"push", &[v])?;
    Ok(())
}
fn len(p: L<'_>) -> Result<f64> {
    n(p, c"length")
}
fn or_empty(v: L<'_>) -> Result<L<'_>> {
    string(fallback(v, "".into())?)
}
fn set<'a>(p: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let a = array(p)?;
    for &v in values {
        push(a, v)?;
    }
    p.global()?.get(c"Set")?.construct(&[a])
}
fn idx<'a>(p: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"index")?, method, args)
}
fn fs<'a>(p: L<'a>, method: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"fs")?, method, args)
}
fn searchable<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = or_empty(a[0])?;
    flag(
        p,
        id.truthy()?
            && !call(p.get(c"synthetic")?, c"has", &[id])?.truthy()?
            && !call(id, c"includes", &[text(p, "__aux__")?])?.truthy()?,
    )
}
fn message_text<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let m = a[0];
    if !m.truthy()? || !object(m)? {
        return text(p, "");
    }
    if !call(p.get(c"roles")?, c"has", &[m.get(c"role")?])?.truthy()? {
        return text(p, "");
    }
    let body = m.get(c"content")?;
    if body.kind()? == sys::ValueType::napi_string {
        Ok(body)
    } else {
        text(p, "")
    }
}
fn message_time<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let m = a[0];
    let raw = if m.truthy()? && object(m)? {
        m.get(c"ts")?
    } else {
        null(p)?
    };
    let t = match raw.kind()? {
        sys::ValueType::napi_number => raw.number()?,
        sys::ValueType::napi_string => {
            call(p.global()?.get(c"Date")?, c"parse", &[raw])?.number()?
        }
        _ => 0.,
    };
    num(
        p,
        if t.is_finite() && t > 0. {
            t.floor()
        } else {
            0.
        },
    )
}
fn task_id<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let m = a[0];
    if !m.truthy()? || !object(m)? {
        return text(p, "");
    }
    let id = m.get(c"taskId")?;
    if id.kind()? == sys::ValueType::napi_string {
        Ok(id)
    } else if id.kind()? == sys::ValueType::napi_number && id.number()?.is_finite() {
        string(id)
    } else {
        text(p, "")
    }
}
fn chunks<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let body = if a[0].nullish()? {
        text(p, "")?
    } else {
        string(a[0])?
    };
    let out = array(p)?;
    let length = len(body)?;
    let mut start = 0.;
    while start < length {
        let piece = call(body, c"slice", &[num(p, start)?, num(p, start + 400.)?])?;
        if len(call(piece, c"trim", &[])?)? >= 6. {
            push(out, piece)?;
        }
        if start + 400. >= length {
            break;
        }
        start += 340.;
    }
    Ok(out)
}
fn hash<'a>(p: L<'a>, piece: L<'a>) -> Result<L<'a>> {
    p.get(c"hashOf")?.call_plain(&[piece])
}
// Shared by whole-file and streaming paths; ordinal advances before deduplication.
fn append_message<'a>(p: L<'a>, state: L<'a>, message: L<'a>) -> Result<()> {
    let body = message_text(p, &mut [message])?;
    if !body.truthy()? {
        return Ok(());
    }
    let id = message.get(c"id")?;
    let id = if id.truthy()? {
        id
    } else {
        message.get(c"messageId")?
    };
    let item = or_empty(id)?;
    let task = task_id(p, &mut [message])?;
    let ts = message_time(p, &mut [message])?;
    chunks(p, &mut [body])?.for_each(|piece| {
        let ord = state.get(c"cursor")?;
        state.set(c"cursor", num(p, ord.number()? + 1.)?)?;
        let h = hash(p, piece)?;
        let seen = state.get(c"seen")?;
        if call(seen, c"has", &[h])?.truthy()? {
            return Ok(());
        }
        call(seen, c"add", &[h])?;
        push(
            state.get(c"rows")?,
            fields(
                p,
                &[
                    ("scope", text(p, SCOPE)?),
                    ("refId", string(state.get(c"id")?)?),
                    ("ord", ord),
                    ("itemId", item),
                    ("kind", message.get(c"role")?),
                    ("dirId", state.get(c"dirId")?),
                    ("taskId", task),
                    ("text", piece),
                    (
                        "updatedAt",
                        if ts.truthy()? {
                            ts
                        } else {
                            state.get(c"mtime")?
                        },
                    ),
                    ("sourceMtime", state.get(c"mtime")?),
                ],
            )?,
        )
    })
}
fn rows<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[2])?;
    let s = fields(
        p,
        &[
            ("id", a[0]),
            ("dirId", with_default(o.get(c"dirId")?, text(p, "")?)?),
            ("mtime", with_default(o.get(c"updatedAt")?, num(p, 0.)?)?),
            ("seen", set(p, &[])?),
            ("rows", array(p)?),
            ("cursor", num(p, 0.)?),
        ],
    )?;
    if a[1].is_array()? {
        a[1].for_each(|m| append_message(p, s, m))?;
    }
    fields(
        p,
        &[("rows", s.get(c"rows")?), ("candidates", s.get(c"cursor")?)],
    )
}
fn list<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let h = p.get(c"history")?;
    let out = array(p)?;
    if callable(h.get(c"listSessionIds")?)? {
        let ids = call(h, c"listSessionIds", &[])?; // Array.filter skips holes.
        for i in 0..len(ids)? as u32 {
            if call(
                p.global()?.get(c"Reflect")?,
                c"has",
                &[ids, num(p, i as f64)?],
            )?
            .truthy()?
            {
                let id = ids.element(i)?;
                if searchable(p, &mut [id])?.truthy()? {
                    push(out, id)?;
                }
            }
        }
    }
    Ok(out)
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let index = o.get(c"index")?;
    let history = o.get(c"history")?;
    // Preserve parameter destructuring before validation and stream probing.
    let fs_port = with_default(o.get(c"fsImpl")?, ports.get(c"fs")?)?;
    let logger = with_default(o.get(c"logger")?, ports.global()?.get(c"console")?)?;
    let clock = with_default(o.get(c"now")?, ports.global()?.get(c"Date")?.get(c"now")?)?;
    let block = with_default(o.get(c"blockBytes")?, num(ports, BLOCK)?)?;
    let resolve = with_default(o.get(c"resolveDirId")?, null(ports)?)?;
    if !index.truthy()? || !callable(index.get(c"upsert")?)? {
        return Err(o.type_error("message corpus requires a search index"));
    }
    if !history.truthy()? || !callable(history.get(c"listSessionIds")?)? {
        return Err(o.type_error("message corpus requires a chat history repository"));
    }
    let p = spread(ports)?;
    p.set(c"index", index)?;
    p.set(c"history", history)?;
    p.set(c"fs", fs_port)?;
    p.set(c"logger", logger)?;
    p.set(c"now", clock)?;
    p.set(c"resolveDirId", resolve)?;
    let mut stream = callable(history.get(c"fileFor")?)?;
    for key in [c"openSync", c"readSync", c"closeSync", c"fstatSync"] {
        if stream {
            stream = callable(fs_port.get(key)?)?;
        }
    }
    p.set(c"canStream", flag(p, stream)?)?;
    let b = block.explicit_number()?.floor();
    p.set(
        c"block",
        num(
            p,
            if b == 0. || b.is_nan() {
                BLOCK
            } else {
                b.max(1.)
            },
        )?,
    )?;
    defaulted_methods(
        p,
        &[
            ("listSessions", 0, 0, list),
            ("syncAll", 1, 1, |p, a| drain(sweep::steps(p, a)?)),
            ("syncAllSteps", 0, 1, sweep::steps),
            ("prune", 0, 0, sweep::prune),
            ("syncSession", 2, 2, |p, a| drain(stream::steps(p, a)?)),
            ("syncSessionSteps", 1, 2, stream::steps),
            ("search", 1, 1, |p, a| {
                let o = spread(a[0])?;
                o.set(c"scope", text(p, SCOPE)?)?;
                idx(p, c"search", &[o])
            }),
            ("stats", 0, 0, |p, _| idx(p, c"stats", &[])),
        ],
    )?
    .freeze()
}
fn drain(g: L<'_>) -> Result<L<'_>> {
    loop {
        let s = call(g, c"next", &[])?;
        if s.get(c"done")?.truthy()? {
            return s.get(c"value");
        }
    }
}
fn step<'a>(p: L<'a>, done: bool, value: L<'a>) -> Result<L<'a>> {
    fields(p, &[("value", value), ("done", flag(p, done)?)])
}
// State is retained by N-API callback owners, never by borrowed handles across calls.
fn iterator(p: L<'_>, next: Action) -> Result<L<'_>> {
    let out = methods(
        p,
        &[
            ("next", 1, next),
            ("return", 1, |p, a| {
                if p.get(c"running")?.truthy()? {
                    return Err(p.type_error("Generator is already running"));
                }
                close(p)?;
                p.set(c"done", flag(p, true)?)?;
                step(p, true, a[0])
            }),
            ("throw", 1, |p, a| {
                if p.get(c"running")?.truthy()? {
                    return Err(p.type_error("Generator is already running"));
                }
                close(p)?;
                p.set(c"done", flag(p, true)?)?;
                Err(a[0].throw_error())
            }),
        ],
    )?;
    out.define_key(
        p.global()?.get(c"Symbol")?.get(c"iterator")?,
        function(out, "[Symbol.iterator]", 0, 0, constant)?,
    )?;
    Ok(out)
}
fn close(p: L<'_>) -> Result<()> {
    let child = p.get(c"child")?;
    if !child.nullish()? {
        call(child, c"return", &[])?;
        p.set(c"child", null(p)?)?;
    }
    let fd = p.get(c"fd")?;
    if !fd.undefined()? {
        p.catch(|| fs(p, c"closeSync", &[fd]))?;
        p.delete(c"fd")?;
    }
    Ok(())
}
fn guarded_next<'a>(p: L<'a>, run: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    if p.get(c"done")?.truthy()? {
        return step(p, true, undef(p)?);
    }
    if p.get(c"running")?.truthy()? {
        return Err(p.type_error("Generator is already running"));
    }
    p.set(c"running", flag(p, true)?)?;
    let result = run();
    let exception = if result.is_err() {
        p.exception_value()?
    } else {
        None
    };
    p.set(c"running", flag(p, false)?)?;
    match result {
        Ok(v) => {
            if v.get(c"done")?.truthy()? {
                p.set(c"done", flag(p, true)?)?;
                close(p)?;
            }
            Ok(v)
        }
        Err(e) => {
            p.set(c"done", flag(p, true)?)?;
            close(p)?;
            Err(if let Some(ex) = exception {
                ex.throw_error()
            } else {
                e
            })
        }
    }
}
#[napi]
pub fn message_corpus_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let roles = set(p, &[text(p, "user")?, text(p, "assistant")?])?;
    let synthetic = set(p, &[text(p, "__aux__")?, text(p, "__gateway__")?])?;
    p.set(c"roles", roles)?;
    p.set(c"synthetic", synthetic)?;
    let out = defaulted_methods(
        p,
        &[
            ("chunkText", 1, 1, chunks),
            ("createMessageCorpus", 0, 1, create),
            ("isSearchableSession", 1, 1, searchable),
            ("messageTaskId", 1, 1, task_id),
            ("messageText", 1, 1, message_text),
            ("messageTime", 1, 1, message_time),
            ("sessionChunkRows", 2, 3, rows),
        ],
    )?;
    for (k, v) in [
        ("BLOCK_BYTES", BLOCK),
        ("CHUNK_CHARS", 400.),
        ("CHUNK_OVERLAP", 60.),
        ("MIN_CHUNK_CHARS", 6.),
    ] {
        out.define_key(text(p, k)?, num(p, v)?)?;
    }
    out.set(c"MESSAGE_SCOPE", text(p, SCOPE)?)?;
    out.set(c"TAIL_SCOPE", text(p, TAIL)?)?;
    out.set(c"INDEXED_ROLES", roles)?;
    out.set(c"SYNTHETIC_SESSION_IDS", synthetic)?;
    Ok(out.raw())
}
