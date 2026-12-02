//! Compose the async Rust OpenCode reader with the live session and checkpoint.
//! A rotation must still refer to the same model and native session after await.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
const DEFAULT_THRESHOLD: f64 = 0.85;
fn clamp(v: L<'_>) -> Result<L<'_>> {
    let n = v.explicit_number()?;
    num(
        v,
        if n.is_finite() {
            n.clamp(0.5, 0.95)
        } else {
            DEFAULT_THRESHOLD
        },
    )
}
fn threshold(env: L<'_>) -> Result<L<'_>> {
    let v = env.get(c"MULTICC_OPENCODE_CONTEXT_THRESHOLD")?;
    if v.nullish()? || v.is_string("")? {
        num(v, DEFAULT_THRESHOLD)
    } else {
        clamp(v)
    }
}
fn native_id(rec: L<'_>) -> Result<L<'_>> {
    let stream = rec.get(c"_streamSessionId")?;
    if stream.truthy()? {
        Ok(stream)
    } else {
        rec.get(c"cliSessionId")
    }
}
fn on_error<'a>(f: L<'a>, err: L<'a>, reader: bool) -> Result<L<'a>> {
    let reason = if reader { "read-failed" } else { "error" };
    let logger = f.get(c"deps")?.get(c"logger")?;
    let warn = logger.optional(c"warn")?;
    if !warn.nullish()? {
        let name = if reader {
            "opencode_context_read_failed"
        } else {
            "opencode_context_guard_failed"
        };
        warn.call(
            logger,
            &[
                text(f, name)?,
                fields(
                    f,
                    &[("reason", or(err.optional(c"code")?, text(f, reason)?)?)],
                )?,
            ],
        )?;
    }
    if reader {
        fields(
            f,
            &[("found", flag(f, false)?), ("reason", text(f, reason)?)],
        )
    } else {
        fields(
            f,
            &[
                ("action", text(f, "skipped")?),
                ("reason", text(f, reason)?),
            ],
        )?
        .freeze()
    }
}
fn read<'a>(f: L<'a>, op: Option<&str>, id: L<'a>, arg: Option<(&str, L<'a>)>) -> Result<L<'a>> {
    async_result(f, || {
        let run = || {
            let native = f.get(c"getNative")?.call_plain(&[])?;
            let value = spread(f.get(c"config")?)?;
            if let Some(op) = op {
                value.set(c"op", text(f, op)?)?
            }
            value.set(c"sessionId", id)?;
            if let Some((key, v)) = arg {
                value.set_key(text(f, key)?, v)?
            }
            let result = call(native, c"readOpencodeContext", &[stringify(value)?])?;
            then(result, f, |_, a| parse(a[0]))
        };
        match run() {
            Ok(v) => recover(v, f, |f, a| on_error(f, a[0], true)),
            Err(err) => on_error(f, caught_value(f, err)?, true),
        }
    })
}
fn data_path<'a>(p: L<'a>, d: L<'a>, env: L<'a>, home: L<'a>, is_db: bool) -> Result<L<'a>> {
    let (key, xdg, file) = if is_db {
        (c"dbPath", c"XDG_DATA_HOME", "opencode.db")
    } else {
        (c"cachePath", c"XDG_CACHE_HOME", "models.json")
    };
    let custom = d.get(key)?;
    if custom.truthy()? {
        return Ok(custom);
    }
    let mut base = env.get(xdg)?;
    let join = p.get(c"join")?;
    if !base.truthy()? {
        base = if is_db {
            join.call_plain(&[home, text(p, ".local")?, text(p, "share")?])?
        } else {
            join.call_plain(&[home, text(p, ".cache")?])?
        };
    }
    join.call_plain(&[base, text(p, "opencode")?, text(p, file)?])
}
fn reader<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let env = or(d.get(c"env")?, p.get(c"env")?)?;
    let home = env.get(c"HOME")?;
    let home = if home.truthy()? {
        home
    } else {
        p.get(c"homedir")?.call_plain(&[])?
    };
    let db = data_path(p, d, env, home, true)?;
    let cache = data_path(p, d, env, home, false)?;
    let limit = if !d.get(c"threshold")?.nullish()? {
        clamp(d.get(c"threshold")?)?
    } else {
        threshold(env)?
    };
    let cfg = fields(
        p,
        &[("dbPath", db), ("cachePath", cache), ("threshold", limit)],
    )?;
    let f = fields(
        p,
        &[
            ("config", cfg),
            ("deps", d),
            ("getNative", or(d.get(c"getNative")?, p.get(c"getNative")?)?),
        ],
    )?;
    let api = methods(
        f,
        &[
            ("read", 2, |f, a| {
                read(f, None, a[0], Some(("modelId", a[1])))
            }),
            ("cursor", 1, |f, a| read(f, Some("cursor"), a[0], None)),
            ("turnUsage", 2, |f, a| {
                read(f, Some("turn_usage"), a[0], Some(("cursor", a[1])))
            }),
        ],
    )?;
    api.set(c"threshold", limit)?;
    api.freeze()
}
fn plan<'a>(native: L<'a>, record: L<'a>, usage: L<'a>) -> Result<L<'a>> {
    let projection = pick(record, &[c"kind", c"cliSessionId", c"_streamSessionId"])?;
    parse(call(
        native,
        c"planOpencodeContext",
        &[stringify(fields(
            native,
            &[("record", projection), ("usage", usage)],
        )?)?],
    )?)?
    .freeze()
}
fn guard<'a>(p: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let context = d.get(c"contextReader")?;
    let reader = if context.truthy()? {
        context
    } else {
        reader(p, d)?
    };
    let f = fields(
        p,
        &[
            ("reader", reader),
            ("deps", d),
            ("getNative", or(d.get(c"getNative")?, p.get(c"getNative")?)?),
        ],
    )?;
    defaulted_methods(
        f,
        &[("enforce", 0, 1, |f, a| {
            async_result(f, || {
                let run = || {
                    let rec = default_object(a[0])?;
                    let native = f.get(c"getNative")?.call_plain(&[])?;
                    let id = native_id(rec)?;
                    if !id.truthy()? {
                        return plan(native, rec, null(f)?);
                    }
                    let usage = call(
                        f.get(c"reader")?,
                        c"read",
                        &[id, or(rec.get(c"model")?, null(f)?)?],
                    )?;
                    let state = fields(f, &[("native", native), ("rec", rec)])?;
                    then(usage, state, |state, a| {
                        plan(state.get(c"native")?, state.get(c"rec")?, a[0])
                    })
                };
                match run() {
                    Ok(v) => recover(v, f, |f, a| on_error(f, a[0], false)),
                    Err(err) => on_error(f, caught_value(f, err)?, false),
                }
            })
        })],
    )?
    .freeze()
}
fn port<'a>(d: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    d.get(k)?.call_plain(a)
}
fn apply<'a>(st: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let d = st.get(c"deps")?;
    let rec = st.get(c"rec")?;
    let check = d.get(c"assertCurrent")?;
    if !check.nullish()? {
        check.call_plain(&[])?;
    }
    if !st.get(c"id")?.equals(native_id(rec)?)? || !st.get(c"model")?.equals(rec.get(c"model")?)? {
        return fields(
            st,
            &[
                ("action", text(st, "skipped")?),
                ("reason", text(st, "native_changed")?),
            ],
        );
    }
    if !v.get(c"action")?.is_string("rotate")? {
        return Ok(v);
    }
    let h = st.get(c"host")?;
    let cli = h.get(c"cliSwitchState")?;
    let build = cli.get(c"buildHandoffCheckpoint")?;
    let clear = cli.get(c"clearAllNativeCliStates")?;
    let frame = fields(
        st,
        &[
            ("build", build),
            ("rec", rec),
            ("history", d.get(c"history")?),
        ],
    )?;
    let checkpoint = function(frame, "checkpoint", 0, 0, |f, _| {
        let cli = text(f, "opencode")?;
        f.get(c"build")?.call_plain(&[fields(
            f,
            &[
                ("session", f.get(c"rec")?),
                ("fromCli", cli),
                ("toCli", cli),
                ("history", f.get(c"history")?.call_plain(&[])?),
            ],
        )?])
    })?;
    let handoff = call(
        h.get(c"getNative")?.call_plain(&[])?,
        c"prepareOpencodeRotationHandoff",
        &[rec, checkpoint, h.get(c"checkpointId")?],
    )?;
    rec.assign(c"pendingCliHandoff", handoff)?;
    let cleared = clear.call_plain(&[rec])?;
    port(d, c"rememberActiveCliState", &[rec])?;
    port(
        d,
        c"savePersistedSessionsBestEffort",
        &[text(d, "runtime.opencode-context-rotate")?],
    )?;
    let name = text(d, "opencode_context_rotated")?;
    let session = d.get(c"sessionName")?;
    let log = fields(
        d,
        &[
            ("sessionId", session),
            ("rotatedCliSessionId", v.get(c"cliSessionId")?),
            ("reason", v.get(c"reason")?),
            ("tokensTotal", v.get(c"tokensTotal")?),
            ("contextLimit", v.get(c"contextLimit")?),
            ("ratio", v.get(c"ratio")?),
            ("threshold", v.get(c"threshold")?),
            ("clearedNativeSessions", cleared),
        ],
    )?;
    call(d.get(c"logger")?, c"warn", &[name, log])?;
    port(
        d,
        c"appendEvent",
        &[rec.get(c"dirId")?, name, v.get(c"message")?, session],
    )?;
    port(
        d,
        c"chatBroadcast",
        &[
            session,
            fields(
                d,
                &[
                    ("type", text(d, "system")?),
                    ("subtype", text(d, "native_context_rotated")?),
                    ("auto", flag(d, true)?),
                    ("message", v.get(c"message")?),
                ],
            )?,
        ],
    )?;
    Ok(v)
}
#[napi]
pub fn opencode_context_host(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let h = L::new(&env, ports);
    let api = defaulted_methods(
        h,
        &[
            ("clampThreshold", 1, 1, |_, a| clamp(a[0])),
            ("resolveThreshold", 0, 1, |h, a| {
                threshold(with_default(a[0], h.get(c"env")?)?)
            }),
            ("createOpencodeContextReader", 0, 1, |p, a| {
                reader(p, default_object(a[0])?)
            }),
            ("createOpencodeContextGuard", 0, 1, |p, a| {
                guard(p, default_object(a[0])?)
            }),
            ("enforceOpencodeContextForTurn", 1, 1, |h, a| {
                async_result(h, || {
                    let d = a[0];
                    let rec = d.get(c"persisted")?;
                    let st = fields(
                        h,
                        &[
                            ("host", h),
                            ("deps", d),
                            ("rec", rec),
                            ("id", native_id(rec)?),
                            ("model", rec.get(c"model")?),
                        ],
                    )?;
                    then(call(d.get(c"guard")?, c"enforce", &[rec])?, st, |st, a| {
                        apply(st, a[0])
                    })
                })
            }),
        ],
    )?;
    api.set(c"DEFAULT_THRESHOLD", num(h, DEFAULT_THRESHOLD)?)?;
    Ok(api.raw())
}
