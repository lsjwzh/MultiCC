use super::*;

fn probe<'a>(s: L<'a>, w: L<'a>) -> Result<L<'a>> {
    let url = w.get(c"pollUrl")?;
    if url.truthy()? {
        return then(global(s, c"fetch", &[url])?, s, |_, a| {
            call(a[0], c"text", &[])
        });
    }
    let child = s
        .get(c"exec")?
        .call_plain(&[w.get(c"pollCmd")?, w.get(c"cwd")?])?;
    then(child, s, |s, a| {
        let stdout = fallback(a[0].get(c"stdout")?, V::from(""))?;
        let stderr = fallback(a[0].get(c"stderr")?, V::from(""))?;
        call(text(s, "")?, c"concat", &[stdout, stderr])
    })
}
fn matches<'a>(s: L<'a>, w: L<'a>, out: L<'a>) -> Result<bool> {
    let contains = w.get(c"untilContains")?;
    if contains.truthy()? {
        return call(out, c"includes", &[contains])?.truthy();
    }
    let pattern = w.get(c"untilRegex")?;
    Ok(pattern.truthy()?
        && s.catch(|| {
            call(
                s.global()?.get(c"RegExp")?.construct(&[pattern])?,
                c"test",
                &[out],
            )?
            .truthy()
        })?
        .unwrap_or(false))
}
fn increment(w: L<'_>) -> Result<f64> {
    let n = number(w.get(c"checks")?)? + 1.;
    w.set(c"checks", num(w, n)?)?;
    Ok(n)
}
fn settle<'a>(ctx: L<'a>, out: L<'a>) -> Result<L<'a>> {
    let state = ctx.get(c"state")?;
    let s = state.get(c"s")?;
    let w = ctx.get(c"wait")?;
    let id = w.get(c"id")?;
    let session = w.get(c"session")?;
    let label = fold_string(id)?;
    if matches(s, w, out)? {
        drop_key(s, c"waits", id)?;
        let n = number(w.get(c"checks")?)? + 1.;
        log(s, &format!("poll {label} matched after {n} checks"))?;
        let prefix = fallback(w.get(c"injectPrefix")?, V::from("[轮询条件已满足]"))?;
        let msg = call(
            string(prefix)?,
            c"concat",
            &[
                text(s, "\n")?,
                call(out, c"slice", &[num(s, 0.)?, num(s, 4000.)?])?,
            ],
        )?;
        progress::deliver(s, session, msg, undef(s)?, false)?;
    } else {
        let n = increment(w)?;
        if n >= number(w.get(c"maxChecks")?)? {
            drop_key(s, c"waits", id)?;
            log(s, &format!("poll {label} gave up after {n} checks"))?;
            progress::deliver(s,session,text(s,&format!("[轮询超时] 等待的条件在 {n} 次检查后仍未满足，请决定是继续等待还是改用其它方式。"))?,undef(s)?,false)?;
        } else {
            w.set(
                c"nextAt",
                after(s, state.get(c"now")?, w.get(c"intervalSec")?)?,
            )?;
        }
    }
    undef(s)
}
fn advance(state: L<'_>) -> Result<L<'_>> {
    let s = state.get(c"s")?;
    let now = state.get(c"now")?;
    let waits = state.get(c"snapshot")?;
    let mut i = number(state.get(c"index")?)? as u32;
    let len = number(waits.get(c"length")?)? as u32;
    while i < len {
        let w = waits.element(i)?;
        i += 1;
        state.set(c"index", num(s, i as f64)?)?;
        if w.get(c"mode")?.is_string("callback")? {
            if number(now)? >= number(w.get(c"expireAt")?)? {
                let id = w.get(c"id")?;
                drop_key(s, c"waits", id)?;
                log(s, &format!("callback {} timed out", fold_string(id)?))?;
            }
            continue;
        }
        if w.get(c"inFlight")?.truthy()? || number(now)? < number(w.get(c"nextAt")?)? {
            continue;
        }
        w.set(c"inFlight", flag(s, true)?)?;
        let ctx = fields(s, &[("state", state), ("wait", w)])?;
        let result = then(async_result(s, || probe(s, w))?, ctx, |ctx, a| {
            settle(ctx, a[0])
        })?;
        let recovered = recover(result, ctx, |ctx, a| {
            let state = ctx.get(c"state")?;
            let s = state.get(c"s")?;
            let w = ctx.get(c"wait")?;
            increment(w)?;
            w.set(
                c"nextAt",
                after(s, state.get(c"now")?, w.get(c"intervalSec")?)?,
            )?;
            log(
                s,
                &format!(
                    "poll {} probe error: {}",
                    fold_string(w.get(c"id")?)?,
                    fold_string(a[0].get(c"message")?)?
                ),
            )?;
            undef(s)
        })?;
        let ready = call(
            recovered,
            c"finally",
            &[function(w, "probeFinished", 0, 0, |w, _| {
                w.set(c"inFlight", flag(w, false)?)?;
                undef(w)
            })?],
        )?;
        return then(ready, state, |state, _| advance(state));
    }
    undef(s)
}
pub(super) fn tick<'a>(s: L<'a>, now: L<'a>) -> Result<L<'a>> {
    let now = moment(s, now)?;
    let values = call(s.get(c"waits")?, c"values", &[])?;
    let snapshot = call(s.global()?.get(c"Array")?, c"from", &[values])?;
    advance(fields(
        s,
        &[
            ("s", s),
            ("now", now),
            ("snapshot", snapshot),
            ("index", num(s, 0.)?),
        ],
    )?)
}
