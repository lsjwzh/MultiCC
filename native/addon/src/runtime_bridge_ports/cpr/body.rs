use super::*;
pub(super) fn read<'a>(p: L<'a>, req: L<'a>) -> Result<L<'a>> {
    start_task(state(p, &[("req", req)])?, |p, _| {
        let req = p.get(c"req")?;
        if req.get(c"body")?.truthy()?
            && object(req.get(c"body")?)?
            && length(keys(req.get(c"body")?)?)? > 0
        {
            return complete(p, stringify(req.get(c"body")?)?);
        }
        p.set(c"iterator", super::super::iteration::open(req)?)?;
        p.set(c"chunks", array(p)?)?;
        p.set(c"bytes", num(p, 0.)?)?;
        read_next(p)
    })
}
fn read_next(p: L<'_>) -> Result<L<'_>> {
    await_into(
        p,
        super::super::iteration::next(p.get(c"iterator")?, &[])?,
        |p, a| {
            let value = super::super::iteration::checked(a[0])?;
            if value.get(c"done")?.truthy()? {
                return complete(
                    p,
                    call(
                        call(p.global()?.get(c"Buffer")?, c"concat", &[p.get(c"chunks")?])?,
                        c"toString",
                        &[text(p, "utf8")?],
                    )?,
                );
            }
            let chunk = value.get(c"value")?;
            let result = (|| {
                let bytes = numeric_left_add(p.get(c"bytes")?, chunk.get(c"length")?)?;
                p.set(c"bytes", bytes)?;
                if bytes.number()? > 52428800. {
                    let error = error_value(p, "请求正文超过限制")?;
                    error.assign(c"statusCode", num(p, 413.)?)?;
                    return Err(error.throw_error());
                }
                push(p.get(c"chunks")?, chunk)?;
                undef(p)
            })();
            if let Err(error) = result {
                let cause = caught_value(p, error)?;
                p.set(c"cause", cause)?;
                let closed = async_result(p, || {
                    super::super::iteration::close(p.get(c"iterator")?, &[])
                })?;
                return await_into(
                    p,
                    closed,
                    |p, _| reject_task(p, &mut [p.get(c"cause")?]),
                    |p, _| reject_task(p, &mut [p.get(c"cause")?]),
                );
            }
            read_next(p)
        },
        reject_task,
    )
}
pub(super) fn writable(res: L<'_>) -> Result<L<'_>> {
    promise(fields(res, &[("res", res)])?, |p, a| {
        callbacks(p, a)?;
        let done = function(p, "done", 0, 0, |p, _| {
            for event in ["drain", "close", "error"] {
                call(
                    p.get(c"res")?,
                    c"removeListener",
                    &[text(p, event)?, p.get(c"done")?],
                )?;
            }
            p.get(c"resolve")?.call_plain(&[])?;
            undef(p)
        })?;
        p.set(c"done", done)?;
        for event in ["drain", "close", "error"] {
            call(p.get(c"res")?, c"once", &[text(p, event)?, done])?;
        }
        if p.get(c"res")?.get(c"destroyed")?.truthy()?
            || p.get(c"res")?.get(c"writableEnded")?.truthy()?
        {
            done.call_plain(&[])?;
        }
        undef(p)
    })
}
