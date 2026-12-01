use super::*;
fn log<'a>(p: L<'a>, key: &CStr, message: L<'a>) -> Result<()> {
    let logger = p.get(c"logger")?;
    if !logger.nullish()? {
        let f = logger.get(key)?;
        if !f.nullish()? {
            f.call(logger, &[message])?;
        }
    }
    Ok(())
}
fn root_missing(p: L<'_>) -> Result<bool> {
    let root = p.get(c"history")?.get(c"root")?;
    if !root.truthy()? || !callable(p.get(c"fs")?.get(c"existsSync")?)? {
        return Ok(false);
    }
    Ok(p.catch(|| Ok(!fs(p, c"existsSync", &[root])?.truthy()?))?
        .unwrap_or(true))
}
fn prune_summary<'a>(p: L<'a>, ids: L<'a>, known: L<'a>, force: bool) -> Result<L<'a>> {
    let live = p.global()?.get(c"Set")?.construct(&[ids])?;
    let empty = !force && len(ids)? == 0. && len(known)? > 0. && root_missing(p)?;
    let stale = array(p)?;
    if !empty {
        known.for_each(|r| {
            let id = r.get(c"refId")?;
            if !call(live, c"has", &[id])?.truthy()? {
                push(stale, id)?;
            }
            Ok(())
        })?;
        for scope in [SCOPE, TAIL] {
            let dead = array(p)?;
            if callable(p.get(c"index")?.get(c"listMarkers")?)? {
                idx(p, c"listMarkers", &[text(p, scope)?])?.for_each(|id| {
                    if !call(live, c"has", &[id])?.truthy()? {
                        push(dead, id)?;
                    }
                    Ok(())
                })?;
            }
            idx(p, c"dropMarkers", &[text(p, scope)?, dead])?;
        }
    }
    let removed = if len(stale)? > 0. {
        idx(p, c"removeRefs", &[text(p, SCOPE)?, stale])?
    } else {
        num(p, 0.)?
    };
    let summary = fields(
        p,
        &[
            ("removedRefs", num(p, len(stale)?)?),
            ("removedChunks", removed),
        ],
    )?;
    if empty {
        summary.set(c"pruneSkipped", num(p, len(known)?)?)?;
        summary.set(c"pruneSkippedReason", text(p, "no-sources-discovered")?)?;
        log(p,c"warn",text(p,&format!("search_index_prune_skipped: 0 个来源被发现，保留已有的 {} 个来源（确认要清空请加 --force）",len(known)?))?)?;
    }
    Ok(summary)
}
pub(super) fn prune<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let ids = list(p, &mut [])?;
    let known = idx(p, c"listRefs", &[text(p, SCOPE)?])?;
    prune_summary(p, ids, known, false)
}
pub(super) fn steps<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = spread(p)?;
    s.set(c"corpus", p)?;
    let o = default_object(a[0])?;
    s.set(
        c"options",
        fields(
            p,
            &[
                ("force", with_default(o.get(c"force")?, flag(p, false)?)?),
                ("quietMs", with_default(o.get(c"quietMs")?, num(p, 0.)?)?),
                (
                    "maxBytes",
                    with_default(o.get(c"maxBytes")?, num(p, f64::INFINITY)?)?,
                ),
            ],
        )?,
    )?;
    let out = iterator(s, |p, _| guarded_next(p, || advance(p)))?;
    out.set(
        c"throw",
        function(s, "throw", 1, 1, |p, a| {
            if p.get(c"running")?.truthy()? {
                return Err(p.type_error("Generator is already running"));
            }
            if p.get(c"done")?.truthy()? || p.get(c"child")?.nullish()? {
                p.set(c"done", flag(p, true)?)?;
                return Err(a[0].throw_error());
            }
            p.set(c"throwing", flag(p, true)?)?;
            p.set(c"thrown", a[0])?;
            guarded_next(p, || advance(p))
        })?,
    )?;
    Ok(out)
}
fn initialize(p: L<'_>) -> Result<()> {
    let o = p.get(c"options")?;
    p.set(c"force", with_default(o.get(c"force")?, flag(p, false)?)?)?;
    p.set(c"quietMs", with_default(o.get(c"quietMs")?, num(p, 0.)?)?)?;
    p.set(
        c"maxBytes",
        with_default(o.get(c"maxBytes")?, num(p, f64::INFINITY)?)?,
    )?;
    p.set(c"started", now(p)?)?;
    p.set(c"ids", list(p, &mut [])?)?;
    for key in [
        c"synced", c"skipped", c"hot", c"chunks", c"bytes", c"cursor",
    ] {
        p.set(key, num(p, 0.)?)?;
    }
    let known = idx(p, c"listRefs", &[text(p, SCOPE)?])?;
    p.set(c"known", known)?;
    let refs = p.global()?.get(c"Map")?.construct(&[])?;
    known.for_each(|r| {
        call(refs, c"set", &[r.get(c"refId")?, r])?;
        Ok(())
    })?;
    p.set(c"refs", refs)?;
    p.set(c"initialized", flag(p, true)?)?;
    Ok(())
}
fn increment(p: L<'_>, k: &CStr) -> Result<()> {
    p.set(k, num(p, n(p, k)? + 1.)?)
}
fn advance(p: L<'_>) -> Result<L<'_>> {
    if !p.get(c"initialized")?.truthy()? {
        initialize(p)?;
    }
    let ids = p.get(c"ids")?;
    while n(p, c"cursor")? < len(ids)? {
        let id = ids.element(n(p, c"cursor")? as u32)?;
        let mut child = p.get(c"child")?;
        if child.nullish()? {
            let opts = fields(
                p,
                &[
                    ("force", p.get(c"force")?),
                    ("refs", p.get(c"refs")?),
                    ("quietMs", p.get(c"quietMs")?),
                    ("maxBytes", p.get(c"maxBytes")?),
                ],
            )?;
            // Child owns a fresh session state, not the sweep's counters or flags.
            child = stream::steps(p.get(c"corpus")?, &mut [id, opts])?;
            p.set(c"child", child)?;
        }
        let resumed = if p.get(c"throwing")?.truthy()? {
            p.set(c"throwing", flag(p, false)?)?;
            call(child, c"throw", &[p.get(c"thrown")?])
        } else {
            call(child, c"next", &[])
        };
        let result = match resumed {
            Ok(s) => s,
            Err(e) => {
                let ex = p.exception_value()?;
                let msg = if let Some(ex) = ex {
                    let m = ex.optional(c"message")?;
                    if m.truthy()? {
                        fold_string(m)?
                    } else {
                        fold_string(ex)?
                    }
                } else {
                    e.reason
                };
                log(
                    p,
                    c"warn",
                    text(
                        p,
                        &format!("search_index_session_failed: {}: {msg}", fold_string(id)?),
                    )?,
                )?;
                increment(p, c"skipped")?;
                increment(p, c"cursor")?;
                p.set(c"child", null(p)?)?;
                continue;
            }
        };
        if !result.get(c"done")?.truthy()? {
            return step(p, false, result.get(c"value")?);
        }
        p.set(c"child", null(p)?)?;
        let r = result.get(c"value")?;
        if r.get(c"sessionSkipped")?.truthy()? {
            increment(p, c"skipped")?;
            if r.get(c"hot")?.truthy()? {
                increment(p, c"hot")?;
            }
        } else {
            increment(p, c"synced")?;
            for k in [c"chunks", c"bytes"] {
                p.set(k, add(p.get(k)?, fallback(r.get(k)?, 0.0.into())?)?)?;
            }
        }
        increment(p, c"cursor")?;
        return step(p, false, undef(p)?);
    }
    let pruned = prune_summary(p, ids, p.get(c"known")?, p.get(c"force")?.truthy()?)?;
    let summary = fields(
        p,
        &[
            ("sessions", num(p, len(ids)?)?),
            ("synced", p.get(c"synced")?),
            ("skipped", p.get(c"skipped")?),
            ("hot", p.get(c"hot")?),
            ("chunks", p.get(c"chunks")?),
            ("bytes", p.get(c"bytes")?),
        ],
    )?;
    summary.spread_from(pruned)?;
    summary.set(c"tookMs", num(p, now(p)?.number()? - n(p, c"started")?)?)?;
    log(
        p,
        c"log",
        call(
            text(p, "search_index_sync: ")?,
            c"concat",
            &[json_call(p, c"stringify", summary)?],
        )?,
    )?;
    step(p, true, summary)
}
