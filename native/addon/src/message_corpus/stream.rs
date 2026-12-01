use super::*;
pub(super) fn steps<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    // Destructure options at invocation; defer file and index effects until next().
    let o = default_object(a[1])?;
    let options = fields(
        p,
        &[
            ("force", with_default(o.get(c"force")?, flag(p, false)?)?),
            ("refs", with_default(o.get(c"refs")?, null(p)?)?),
            ("quietMs", with_default(o.get(c"quietMs")?, num(p, 0.)?)?),
            (
                "maxBytes",
                with_default(o.get(c"maxBytes")?, num(p, f64::INFINITY)?)?,
            ),
        ],
    )?;
    let s = spread(p)?;
    s.set(c"sessionId", a[0])?;
    s.set(c"options", options)?;
    iterator(s, |p, _| guarded_next(p, || advance(p)))
}
fn skipped(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("sessionId", p.get(c"id")?),
            ("sessionSkipped", flag(p, true)?),
            ("chunks", num(p, 0.)?),
        ],
    )
}
fn finish<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    step(p, true, v)
}
fn read_tail(p: L<'_>) -> Result<L<'_>> {
    if !callable(p.get(c"index")?.get(c"readMarker")?)? {
        return null(p);
    }
    let state = p
        .catch(|| {
            let raw = idx(p, c"readMarker", &[text(p, TAIL)?, p.get(c"id")?])?;
            if raw.truthy()? {
                json_call(p, c"parse", raw)
            } else {
                null(p)
            }
        })?
        .unwrap_or(null(p)?);
    if !state.truthy()?
        || !state.get(c"v")?.is_number(1.)?
        || state.get(c"win")?.kind()? != sys::ValueType::napi_string
    {
        return null(p);
    }
    for k in [c"off", c"ord", c"at", c"full"] {
        let v = state.get(k)?;
        if !call(p.global()?.get(c"Number")?, c"isSafeInteger", &[v])?.truthy()? || v.number()? < 0.
        {
            return null(p);
        }
    }
    Ok(state)
}
fn file(p: L<'_>) -> Result<L<'_>> {
    call(p.get(c"history")?, c"fileFor", &[p.get(c"id")?])
}
fn whole(p: L<'_>) -> Result<L<'_>> {
    let messages = call(p.get(c"history")?, c"read", &[p.get(c"id")?])?;
    let opts = fields(
        p,
        &[("updatedAt", p.get(c"mtime")?), ("dirId", p.get(c"dirId")?)],
    )?;
    let parsed = rows(p, &mut [p.get(c"id")?, messages, opts])?;
    let rows = parsed.get(c"rows")?;
    let written = idx(p, c"upsert", &[rows])?;
    let pruned = idx(
        p,
        c"pruneRef",
        &[
            text(p, SCOPE)?,
            p.get(c"id")?,
            num(p, n(parsed, c"candidates")? - 1.)?,
        ],
    )?;
    mark_empty(p, len(rows)? > 0.)?;
    idx(p, c"dropMarkers", &[text(p, TAIL)?, ids(p)?])?;
    let result = fields(
        p,
        &[
            ("sessionId", p.get(c"id")?),
            ("sessionSkipped", flag(p, false)?),
            ("chunks", num(p, len(rows)?)?),
            ("pruned", pruned),
        ],
    )?;
    result.spread_from(written)?;
    Ok(result)
}
fn ids(p: L<'_>) -> Result<L<'_>> {
    let a = array(p)?;
    push(a, p.get(c"id")?)?;
    Ok(a)
}
fn mark_empty(p: L<'_>, has: bool) -> Result<()> {
    if has {
        idx(p, c"dropMarkers", &[text(p, SCOPE)?, ids(p)?])?;
    } else {
        idx(
            p,
            c"writeMarker",
            &[text(p, SCOPE)?, p.get(c"id")?, p.get(c"mtime")?],
        )?;
    }
    Ok(())
}
fn alloc(p: L<'_>, size: f64) -> Result<L<'_>> {
    call(p.get(c"Buffer")?, c"allocUnsafe", &[num(p, size)?])
}
fn sub<'a>(p: L<'a>, b: L<'a>, start: f64, end: f64) -> Result<L<'a>> {
    call(b, c"subarray", &[num(p, start)?, num(p, end)?])
}
fn fully<'a>(p: L<'a>, b: L<'a>, length: f64, position: f64) -> Result<f64> {
    let mut got = 0.;
    while got < length {
        let count = fs(
            p,
            c"readSync",
            &[
                p.get(c"fd")?,
                b,
                num(p, got)?,
                num(p, length - got)?,
                num(p, position + got)?,
            ],
        )?
        .number()?;
        if count <= 0. {
            break;
        }
        got += count;
    }
    Ok(got)
}
fn digest(p: L<'_>, offset: f64) -> Result<L<'_>> {
    let h = call(p.get(c"crypto")?, c"createHash", &[text(p, "sha1")?])?;
    let head = offset.min(4096.);
    let start = (offset - 16384.).max(0.);
    let tail = offset - start;
    let b = alloc(p, head.max(tail).max(1.))?;
    call(h, c"update", &[sub(p, b, 0., fully(p, b, head, 0.)?)?])?;
    call(h, c"update", &[sub(p, b, 0., fully(p, b, tail, start)?)?])?;
    call(
        call(h, c"digest", &[text(p, "hex")?])?,
        c"slice",
        &[num(p, 0.)?, num(p, 16.)?],
    )
}
fn looks_array(p: L<'_>) -> Result<bool> {
    let b = alloc(p, 64.)?;
    let count = fully(p, b, 64., 0.)? as u32;
    let mut i = if count >= 3
        && b.element(0)?.is_number(239.)?
        && b.element(1)?.is_number(187.)?
        && b.element(2)?.is_number(191.)?
    {
        3
    } else {
        0
    };
    while i < count && [32., 10., 13., 9.].contains(&b.element(i)?.number()?) {
        i += 1;
    }
    Ok(i < count && b.element(i)?.is_number(91.)?)
}
fn initialize(p: L<'_>) -> Result<Option<L<'_>>> {
    let o = p.get(c"options")?;
    let force = with_default(o.get(c"force")?, flag(p, false)?)?;
    let refs = with_default(o.get(c"refs")?, null(p)?)?;
    let quiet = with_default(o.get(c"quietMs")?, num(p, 0.)?)?;
    let max = with_default(o.get(c"maxBytes")?, num(p, f64::INFINITY)?)?;
    p.set(c"id", or_empty(p.get(c"sessionId")?)?)?;
    let id = p.get(c"id")?;
    if !id.truthy()?
        || !searchable(p, &mut [id])?.truthy()?
        || !p.get(c"index")?.get(c"available")?.truthy()?
    {
        return Ok(Some(skipped(p)?));
    }
    let mtime = p
        .catch(|| {
            Ok(fs(p, c"statSync", &[file(p)?])?
                .get(c"mtimeMs")?
                .number()?
                .floor())
        })?
        .unwrap_or(0.);
    p.set(c"mtime", num(p, mtime)?)?;
    if mtime == 0. || mtime.is_nan() {
        return Ok(Some(skipped(p)?));
    }
    let known = if refs.truthy()? {
        call(refs, c"get", &[id])?
    } else {
        let refs = idx(p, c"listRefs", &[text(p, SCOPE)?])?;
        let mut found = undef(p)?;
        for i in 0..len(refs)? as u32 {
            let r = refs.element(i)?;
            if r.get(c"refId")?.equals(id)? {
                found = r;
                break;
            }
        }
        found
    };
    let resolve = p.get(c"resolveDirId")?;
    let dir = if callable(resolve)? {
        p.catch(|| or_empty(resolve.call_plain(&[id])?))?
            .unwrap_or(text(p, "")?)
    } else {
        text(p, "")?
    };
    let prev = if known.truthy()? {
        known.get(c"dirId")?
    } else {
        text(p, "")?
    };
    p.set(
        c"dirId",
        if dir.truthy()? {
            dir
        } else {
            fallback(prev, "".into())?
        },
    )?;
    let tail = if force.truthy()? {
        null(p)?
    } else {
        read_tail(p)?
    };
    if !force.truthy()? {
        let count = if known.truthy()? {
            known.get(c"chunks")?
        } else {
            num(p, 0.)?
        };
        if known.truthy()?
            && dir.truthy()?
            && !known.get(c"dirId")?.equals(dir)?
            && callable(p.get(c"index")?.get(c"updateRefDirId")?)?
        {
            idx(p, c"updateRefDirId", &[text(p, SCOPE)?, id, dir])?;
            known.assign(c"dirId", dir)?;
        }
        let settled = now(p)?.number()? - mtime > 1.;
        if known.truthy()? && known.get(c"updatedAt")?.equals(p.get(c"mtime")?)? && settled {
            let r = skipped(p)?;
            r.set(c"chunks", count)?;
            return Ok(Some(r));
        }
        if !known.truthy()?
            && idx(p, c"readMarker", &[text(p, SCOPE)?, id])?.equals(string(p.get(c"mtime")?)?)?
            && settled
        {
            return Ok(Some(skipped(p)?));
        }
        if tail.truthy()? && tail.get(c"at")?.equals(p.get(c"mtime")?)? && settled {
            let r = skipped(p)?;
            r.set(c"chunks", count)?;
            return Ok(Some(r));
        }
        if quiet.number()? > 0. && now(p)?.number()? - mtime < quiet.number()? {
            let r = skipped(p)?;
            r.set(c"chunks", count)?;
            r.set(c"hot", flag(p, true)?)?;
            return Ok(Some(r));
        }
    }
    if !p.get(c"canStream")?.truthy()? {
        return Ok(Some(whole(p)?));
    }
    match (|| fs(p, c"openSync", &[file(p)?, text(p, "r")?]))() {
        Ok(fd) => p.set(c"fd", fd)?,
        Err(e) => {
            if let Some(ex) = p.exception_value()? {
                if ex.truthy()? && ex.get(c"code")?.is_string("ENOENT")? {
                    return Ok(Some(skipped(p)?));
                }
                return Err(ex.throw_error());
            }
            return Err(e);
        }
    }
    let size = fs(p, c"fstatSync", &[p.get(c"fd")?])?
        .get(c"size")?
        .number()?;
    let mut start = 0.;
    let mut ord = 0.;
    let mut full = now(p)?;
    let mut incremental = false;
    if tail.truthy()?
        && n(tail, c"off")? > 0.
        && size >= n(tail, c"off")?
        && callable(p.get(c"index")?.get(c"hashesBefore")?)?
        && now(p)?.number()? - n(tail, c"full")? < 86400000.
        && digest(p, n(tail, c"off")?)?.equals(tail.get(c"win")?)?
    {
        start = n(tail, c"off")?;
        ord = n(tail, c"ord")?;
        full = tail.get(c"full")?;
        incremental = true;
    }
    if !incremental && looks_array(p)? {
        return Ok(Some(whole(p)?));
    }
    if size - start > max.number()? {
        let r = skipped(p)?;
        r.set(c"deferred", flag(p, true)?)?;
        return Ok(Some(r));
    }
    let seeds = if incremental {
        idx(p, c"hashesBefore", &[text(p, SCOPE)?, id, num(p, ord)?])?
    } else {
        array(p)?
    };
    p.set(c"seen", p.global()?.get(c"Set")?.construct(&[seeds])?)?;
    for (k, v) in [
        (c"size", size),
        (c"start", start),
        (c"ord", ord),
        (c"cursor", ord),
        (c"lineStart", start),
        (c"position", start),
        (c"emitted", 0.),
        (c"inserted", 0.),
        (c"updated", 0.),
        (c"skipped", 0.),
    ] {
        p.set(k, num(p, v)?)?;
    }
    for k in [c"rows", c"ring", c"parts"] {
        p.set(k, array(p)?)?;
    }
    p.set(c"full", full)?;
    p.set(c"incremental", flag(p, incremental)?)?;
    p.set(
        c"buffer",
        alloc(p, n(p, c"block")?.min((size - start).max(1.)))?,
    )?;
    p.set(c"initialized", flag(p, true)?)?;
    Ok(None)
}
fn flush(p: L<'_>) -> Result<()> {
    let rows = p.get(c"rows")?;
    if len(rows)? == 0. {
        return Ok(());
    }
    let w = idx(p, c"upsert", &[rows])?;
    for k in [c"inserted", c"updated", c"skipped"] {
        let v = fallback(w.get(k)?, 0.0.into())?;
        // JS += preserves injected index counter coercion, including string results.
        let a = p.get(k)?;
        let sum = add(a, v)?;
        p.set(k, sum)?;
    }
    p.set(c"emitted", num(p, n(p, c"emitted")? + len(rows)?)?)?;
    p.set(c"rows", array(p)?)?;
    Ok(())
}
fn line<'a>(p: L<'a>, bytes: L<'a>, offset: f64) -> Result<()> {
    if len(bytes)? == 0. {
        return Ok(());
    }
    let mut s = call(bytes, c"toString", &[text(p, "utf8")?])?;
    if offset == 0. && call(s, c"charCodeAt", &[num(p, 0.)?])?.is_number(65279.)? {
        s = call(s, c"slice", &[num(p, 1.)?])?;
    }
    let Some(m) = p.catch(|| json_call(p, c"parse", s))? else {
        return Ok(());
    };
    if !m.truthy()? || !object(m)? || m.is_array()? {
        return Ok(());
    }
    let ring = p.get(c"ring")?;
    push(
        ring,
        fields(
            p,
            &[("start", num(p, offset)?), ("cursor", p.get(c"cursor")?)],
        )?,
    )?;
    if len(ring)? > 3. {
        call(ring, c"shift", &[])?;
    }
    append_message(p, p, m)
}
fn concat<'a>(p: L<'a>, parts: L<'a>) -> Result<L<'a>> {
    call(p.get(c"Buffer")?, c"concat", &[parts])
}
fn advance(p: L<'_>) -> Result<L<'_>> {
    if !p.get(c"initialized")?.truthy()? {
        if let Some(r) = initialize(p)? {
            return finish(p, r);
        }
    }
    let size = n(p, c"size")?;
    let mut position = n(p, c"position")?;
    let b = p.get(c"buffer")?;
    while position < size {
        let got = fs(
            p,
            c"readSync",
            &[
                p.get(c"fd")?,
                b,
                num(p, 0.)?,
                num(p, len(b)?.min(size - position))?,
                num(p, position)?,
            ],
        )?
        .number()?;
        if got <= 0. {
            break;
        }
        position += got;
        p.set(c"position", num(p, position)?)?;
        let data = sub(p, b, 0., got)?;
        let mut from = 0.;
        loop {
            let nl = call(data, c"indexOf", &[num(p, 10.)?, num(p, from)?])?.number()?;
            if nl == -1. {
                break;
            }
            let parts = p.get(c"parts")?;
            let segment = sub(p, data, from, nl)?;
            let bytes = if len(parts)? > 0. {
                push(parts, segment)?;
                concat(p, parts)?
            } else {
                segment
            };
            p.set(c"parts", array(p)?)?;
            let start = n(p, c"lineStart")?;
            line(p, bytes, start)?;
            p.set(c"lineStart", num(p, start + len(bytes)? + 1.)?)?;
            from = nl + 1.;
        }
        if from < len(data)? {
            push(
                p.get(c"parts")?,
                call(
                    p.get(c"Buffer")?,
                    c"from",
                    &[sub(p, data, from, len(data)?)?],
                )?,
            )?;
        }
        flush(p)?;
        if position < size {
            return step(p, false, undef(p)?);
        }
    }
    let parts = p.get(c"parts")?;
    if len(parts)? > 0. {
        line(p, concat(p, parts)?, n(p, c"lineStart")?)?;
    }
    flush(p)?;
    let pruned = idx(
        p,
        c"pruneRef",
        &[
            text(p, SCOPE)?,
            p.get(c"id")?,
            num(p, n(p, c"cursor")? - 1.)?,
        ],
    )?;
    mark_empty(p, n(p.get(c"seen")?, c"size")? > 0.)?;
    let ring = p.get(c"ring")?;
    let resume = if len(ring)? > 0. {
        ring.element(0)?
    } else {
        fields(
            p,
            &[("start", p.get(c"start")?), ("cursor", p.get(c"ord")?)],
        )?
    };
    let off = n(resume, c"start")?;
    let state = fields(
        p,
        &[
            ("v", num(p, 1.)?),
            ("off", resume.get(c"start")?),
            ("ord", resume.get(c"cursor")?),
            (
                "win",
                if off > 0. {
                    digest(p, off)?
                } else {
                    text(p, "")?
                },
            ),
            ("at", p.get(c"mtime")?),
            ("full", p.get(c"full")?),
        ],
    )?;
    idx(
        p,
        c"writeMarker",
        &[
            text(p, TAIL)?,
            p.get(c"id")?,
            json_call(p, c"stringify", state)?,
        ],
    )?;
    finish(
        p,
        fields(
            p,
            &[
                ("sessionId", p.get(c"id")?),
                ("sessionSkipped", flag(p, false)?),
                ("chunks", p.get(c"emitted")?),
                ("pruned", pruned),
                ("incremental", p.get(c"incremental")?),
                ("bytes", num(p, size - n(p, c"start")?)?),
                ("inserted", p.get(c"inserted")?),
                ("updated", p.get(c"updated")?),
                ("skipped", p.get(c"skipped")?),
            ],
        )?,
    )
}
