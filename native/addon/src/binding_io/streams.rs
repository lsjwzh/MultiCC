use super::*;

pub(super) fn pump<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        pump_next(fields(
            p,
            &[("reader", a[0]), ("isOpen", a[1]), ("write", a[2])],
        )?)
    })
}

fn pump_next(p: L<'_>) -> Result<L<'_>> {
    if !p.get(c"isOpen")?.call_plain(&[])?.truthy()? {
        return undef(p);
    }
    then(call(p.get(c"reader")?, c"read", &[])?, p, |p, a| {
        let chunk = a[0];
        if chunk.get(c"done")?.truthy()? {
            return undef(p);
        }
        p.get(c"write")?.call_plain(&[chunk.get(c"value")?])?;
        pump_next(p)
    })
}

pub(super) fn read_diagnostic<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let reader = call(a[0], c"getReader", &[])?;
        let state = fields(
            p,
            &[
                ("reader", reader),
                ("signal", a[1]),
                ("limit", a[3]),
                ("length", num(p, 0.)?),
                ("chunks", array(p)?),
                ("interrupted", flag(p, false)?),
            ],
        )?;
        let stopped = promise(state, |p, a| {
            p.set(c"resolveStop", a[0])?;
            undef(p)
        })?;
        state.set(c"stopped", stopped)?;
        let stop = function(state, "stop", 0, 0, |p, _| {
            p.set(c"interrupted", flag(p, true)?)?;
            p.get(c"resolveStop")?
                .call_plain(&[fields(p, &[("done", flag(p, true)?)])?])
        })?;
        state.set(c"stop", stop)?;
        let timer = p.global()?.get(c"setTimeout")?.call_plain(&[stop, a[2]])?;
        state.set(c"timer", timer)?;
        let signal = a[1];
        if signal.optional(c"aborted")?.truthy()? {
            stop.call_plain(&[])?;
        } else if !signal.nullish()? {
            call(
                signal,
                c"addEventListener",
                &[text(p, "abort")?, stop, once(p)?],
            )?;
        }
        let pending = async_result(state, || diagnostic_chunk(state))?;
        let cleaned = finally(ignore(pending)?, state, |p, _| {
            clear_timer(p, p.get(c"timer")?)?;
            let signal = p.get(c"signal")?;
            if !signal.nullish()? {
                call(
                    signal,
                    c"removeEventListener",
                    &[text(p, "abort")?, p.get(c"stop")?],
                )?;
            }
            ignore(call(p.get(c"reader")?, c"cancel", &[])?)?;
            undef(p)
        })?;
        then(cleaned, state, |p, _| {
            let buffer = call(p.global()?.get(c"Buffer")?, c"concat", &[p.get(c"chunks")?])?;
            call(
                call(buffer, c"toString", &[text(p, "utf8")?])?,
                c"trim",
                &[],
            )
        })
    })
}

fn diagnostic_chunk(p: L<'_>) -> Result<L<'_>> {
    let length = p.get(c"length")?.number()?;
    let limit = p.get(c"limit")?.number()?;
    if !(length < limit) || p.get(c"interrupted")?.truthy()? {
        return undef(p);
    }
    let jobs = array_of(
        p,
        &[call(p.get(c"reader")?, c"read", &[])?, p.get(c"stopped")?],
    )?;
    let next = call(p.global()?.get(c"Promise")?, c"race", &[jobs])?;
    then(next, p, |p, a| {
        let part = a[0];
        if part.get(c"done")?.truthy()? {
            return undef(p);
        }
        let bytes = call(p.global()?.get(c"Buffer")?, c"from", &[part.get(c"value")?])?;
        let length = p.get(c"length")?.number()?;
        let limit = p.get(c"limit")?.number()?;
        let chunk = call(bytes, c"subarray", &[num(p, 0.)?, num(p, limit - length)?])?;
        push(p.get(c"chunks")?, chunk)?;
        p.set(c"length", num(p, length + chunk.get(c"length")?.number()?)?)?;
        diagnostic_chunk(p)
    })
}
