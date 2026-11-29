//! Lifecycle of the shared message index. The corpus supplies incremental
//! generators; the slice runner controls their work budget and duty cycle.
mod jobs;
mod query;
use crate::event_push_ports::util::*;
use napi_derive::napi;
const INTERVAL: f64 = 300000.;
const QUIET: f64 = 20000.;
const INLINE: f64 = 4194304.;
const HITS: f64 = 10.;
fn failure<'a>(s: L<'a>, event: &str, error: L<'a>, context: Option<L<'a>>) -> Result<()> {
    let count = s.get(c"failures")?.number()? + 1.;
    s.set(c"failures", num(s, count)?)?;
    if count <= 3. {
        let logger = s.get(c"logger")?;
        let warn = logger.optional(c"warn")?;
        if !warn.nullish()? {
            let cause = or(error.optional(c"message")?, error)?;
            warn.call(
                logger,
                &[
                    cat(
                        s,
                        &[text(s, &format!("search_index_{event}: "))?, string(cause)?],
                    )?,
                    context.unwrap_or(obj(s)?),
                ],
            )?;
        }
    }
    Ok(())
}
fn warming(s: L<'_>) -> Result<bool> {
    Ok(s.get(c"firstScheduled")?.truthy()? && !s.get(c"firstDone")?.truthy()?)
}
fn facts(s: L<'_>) -> Result<L<'_>> {
    let opened = s.get(c"opened")?;
    fields(
        s,
        &[
            ("available", flag(s, s.get(c"corpus")?.truthy()?)?),
            ("reason", or(opened.get(c"reason")?, text(s, "")?)?),
            ("dbFile", opened.get(c"dbFile")?),
            ("dataDir", s.get(c"paths")?.get(c"root")?),
        ],
    )
}
fn status<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    copy(
        facts(s)?,
        &[
            ("started", s.get(c"started")?),
            ("warming", flag(s, warming(s)?)?),
            ("sweeps", s.get(c"sweeps")?),
            ("queued", call(s.get(c"runner")?, c"pending", &[])?),
            ("indexedAt", s.get(c"indexedAt")?),
            ("failures", s.get(c"failures")?),
            ("lastSweep", s.get(c"lastSweep")?),
        ],
    )
}
fn stop(s: L<'_>) -> Result<L<'_>> {
    let timer = s.get(c"timer")?;
    if timer.truthy()? {
        s.global()?.get(c"clearInterval")?.call_plain(&[timer])?;
        s.set(c"timer", null(s)?)?
    }
    call(s.get(c"runner")?, c"clear", &[])?;
    s.set(c"sweepQueued", flag(s, false)?)?;
    clear(s.get(c"queued")?)?;
    s.get(c"api")
}
fn start<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if s.get(c"started")?.truthy()? {
        return s.get(c"api");
    }
    s.set(c"started", flag(s, true)?)?;
    if s.get(c"corpus")?.truthy()? {
        let interval = s.get(c"interval")?;
        if interval.number()? > 0. {
            let tick = function(s, "sweepInterval", 0, 0, jobs::background)?;
            let timer = s
                .global()?
                .get(c"setInterval")?
                .call_plain(&[tick, interval])?;
            s.set(c"timer", timer)?;
            if callable(timer.optional(c"unref")?)? {
                call(timer, c"unref", &[])?;
            }
        }
        if !s.get(c"firstScheduled")?.truthy()? {
            s.set(c"firstScheduled", flag(s, true)?)?;
            jobs::queue_sweep(s, true)?;
        }
    }
    s.get(c"api")
}
fn create<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    let mut dir = o.get(c"dataDir")?;
    if dir.undefined()? {
        dir = p.get(c"resolveDataDir")?.call_plain(&[])?;
    }
    let logger = with_default(o.get(c"logger")?, p.global()?.get(c"console")?)?;
    let now = with_default(o.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let paths = p
        .get(c"createPaths")?
        .call_plain(&[fields(p, &[("dataDir", dir)])?])?;
    let mut opened = o.get(c"index")?;
    if !opened.truthy()? {
        opened = p.get(c"createSearchIndex")?.call_plain(&[fields(
            p,
            &[
                (
                    "dbFile",
                    or(o.get(c"dbFile")?, paths.get(c"searchIndexDbFile")?)?,
                ),
                ("logger", logger),
            ],
        )?])?;
    }
    let mut repo = o.get(c"history")?;
    if !repo.truthy()? {
        repo = p.get(c"repository")?.call_plain(&[fields(
            p,
            &[
                ("root", paths.get(c"chatHistoryDir")?),
                ("reportFailure", p.get(c"reportFailure")?),
            ],
        )?])?
    }
    let corpus = if opened.get(c"available")?.truthy()? {
        let opts = fields(
            p,
            &[
                ("index", opened),
                ("history", repo),
                ("logger", logger),
                (
                    "resolveDirId",
                    with_default(o.get(c"resolveDirId")?, p.get(c"resolveDirId")?)?,
                ),
            ],
        )?;
        for k in [c"fsImpl", c"blockBytes"] {
            let v = o.get(k)?;
            if v.truthy()? {
                opts.set(k, v)?
            }
        }
        p.get(c"createMessageCorpus")?.call_plain(&[opts])?
    } else {
        null(p)?
    };
    let ro = fields(
        p,
        &[
            ("now", now),
            (
                "sliceMs",
                with_default(o.get(c"sliceMs")?, p.get(c"DEFAULT_SLICE_MS")?)?,
            ),
            (
                "duty",
                with_default(o.get(c"duty")?, p.get(c"DEFAULT_DUTY")?)?,
            ),
        ],
    )?;
    let defer = o.get(c"setImmediateImpl")?;
    if callable(defer)? {
        ro.set(
            c"defer",
            function(defer, "defer", 2, 2, |f, a| f.call_plain(a))?,
        )?;
    }
    let runner = p.get(c"createSliceRunner")?.call_plain(&[ro])?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("opened", opened),
            ("paths", paths),
            ("corpus", corpus),
            ("runner", runner),
            ("logger", logger),
            ("now", now),
            ("queued", set(p)?),
            ("quietMs", with_default(o.get(c"quietMs")?, num(p, QUIET)?)?),
            (
                "inline",
                with_default(o.get(c"inlineMaxBytes")?, num(p, INLINE)?)?,
            ),
            (
                "interval",
                with_default(o.get(c"intervalMs")?, num(p, INTERVAL)?)?,
            ),
        ],
    )?;
    for k in [c"started", c"firstScheduled", c"firstDone", c"sweepQueued"] {
        s.set(k, flag(s, false)?)?;
    }
    for k in [c"sweeps", c"indexedAt", c"failures"] {
        s.set(k, num(s, 0.)?)?;
    }
    s.set(c"lastSweep", null(s)?)?;
    s.set(c"timer", null(s)?)?;
    let api = facts(s)?;
    api.set(c"MESSAGE_SCOPE", p.get(c"MESSAGE_SCOPE")?)?;
    api.spread_from(defaulted_methods(
        s,
        &[
            ("start", 0, 0, start),
            ("stop", 0, 0, |s, _| stop(s)),
            ("sweep", 0, 1, jobs::sweep),
            ("sweepInBackground", 0, 0, jobs::background),
            ("syncSession", 1, 1, jobs::sync),
            ("search", 0, 1, |s, a| {
                query::search(s, default_object(a[0])?)
            }),
            ("findMessages", 0, 1, query::find),
            ("stats", 0, 0, query::stats),
            ("status", 0, 0, status),
            ("close", 0, 0, |s, _| {
                stop(s)?;
                call(s.get(c"runner")?, c"stop", &[])?;
                let db = s.get(c"opened")?;
                db.catch(|| call(db, c"close", &[]))?;
                undef(s)
            }),
        ],
    )?)?;
    s.set(c"api", api)?;
    Ok(api)
}
fn shared<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let mut v = o.get(c"dataDir")?;
    if !v.truthy()? {
        v = p.get(c"resolveDataDir")?.call_plain(&[])?;
    }
    let key = p.get(c"absolute")?.call_plain(&[string(v)?])?;
    let runtimes = p.get(c"shared")?;
    let existing = get(runtimes, key)?;
    if existing.truthy()? {
        return Ok(existing);
    }
    let api = create(p, copy(o, &[("dataDir", key)])?)?;
    put(runtimes, key, api)?;
    call(api, c"start", &[])?;
    Ok(api)
}
#[napi]
pub fn search_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"shared", map(p)?)?;
    let out = defaulted_methods(
        p,
        &[
            ("createSearchRuntime", 0, 1, |p, a| create(p, a[0])),
            ("getSharedSearchRuntime", 0, 1, shared),
            ("resetSharedSearchRuntimes", 0, 0, |p, _| {
                let m = p.get(c"shared")?;
                call(m, c"values", &[])?.for_each(|r| {
                    call(r, c"close", &[])?;
                    Ok(())
                })?;
                clear(m)?;
                undef(p)
            }),
        ],
    )?;
    for (key, n) in [
        (c"DEFAULT_HITS", HITS),
        (c"DEFAULT_INTERVAL_MS", INTERVAL),
        (c"QUIET_MS", QUIET),
        (c"INLINE_MAX_BYTES", INLINE),
    ] {
        out.set(key, num(p, n)?)?;
    }
    Ok(out.raw())
}
