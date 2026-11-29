//! Hold only the first bounded authentication error, streaming all other bytes.
use super::*;
fn clear_timer(s: L<'_>) -> Result<()> {
    s.global()?
        .get(c"clearTimeout")?
        .call_plain(&[s.get(c"timer")?])?;
    Ok(())
}
pub(super) fn flush(s: L<'_>) -> Result<()> {
    if !s.get(c"holding")?.truthy()? {
        return Ok(());
    }
    s.set(c"holding", flag(s, false)?)?;
    clear_timer(s)?;
    let res = s.get(c"res")?;
    call(res.get(c"writeHead")?, c"apply", &[res, s.get(c"head")?])?;
    s.get(c"responseChunks")?
        .for_each(|chunk| call(res, c"write", &[chunk]).map(|_| ()))?;
    s.set(c"responseChunks", array(s)?)?;
    oauth_recovery::flush_events(s, false)
}
pub(super) fn body(s: L<'_>) -> Result<L<'_>> {
    let data = call(
        root(s)?.get(c"Buffer")?,
        c"concat",
        &[s.get(c"responseChunks")?],
    )?;
    call(data, c"toString", &[text(s, "utf8")?])
}
fn write<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    if s.get(c"holding")?.truthy()? {
        let size = s.get(c"responseBytes")?.number()? + args[0].get(c"length")?.number()?;
        s.set(c"responseBytes", num(s, size)?)?;
        if size <= 64. * 1024. {
            push(
                s.get(c"responseChunks")?,
                call(root(s)?.get(c"Buffer")?, c"from", &[args[0]])?,
            )?;
            args[2].call_plain(&[])?;
            return undef(s);
        }
        flush(s)?;
    }
    let res = s.get(c"res")?;
    if res.get(c"destroyed")?.truthy()? {
        args[2].call_plain(&[])?;
    } else {
        call(res, c"write", args)?;
    }
    undef(s)
}
fn write_head<'a>(s: L<'a>, args: L<'a>) -> Result<L<'a>> {
    let sink = s.get(c"sink")?;
    let res = s.get(c"res")?;
    let status = args.element(0)?.number()?;
    sink.assign(c"statusCode", num(s, status)?)?;
    let hold = !s.get(c"retry")?.truthy()?
        && s.get(c"credential")?.truthy()?
        && (status == 401. || status == 403.)
        && !res.get(c"headersSent")?.truthy()?;
    s.set(c"holding", flag(s, hold)?)?;
    if hold {
        s.set(c"head", args)?;
        let timer = s.global()?.get(c"setTimeout")?.call_plain(&[
            function(s, "", 0, 0, |s, _| call(s.get(c"sink")?, c"destroy", &[]))?,
            or(
                s.get(c"options")?.get(c"authErrorTimeoutMs")?,
                num(s, 5000.)?,
            )?,
        ])?;
        s.set(c"timer", timer)?;
        if !timer.optional(c"unref")?.nullish()? {
            call(timer, c"unref", &[])?;
        }
    } else {
        call(res.get(c"writeHead")?, c"apply", &[res, args])?;
    }
    Ok(sink)
}
pub(super) fn install(s: L<'_>) -> Result<()> {
    s.set(c"responseChunks", array(s)?)?;
    s.set(c"responseBytes", num(s, 0.)?)?;
    let done = s
        .global()?
        .get(c"Promise")?
        .construct(&[function(s, "", 1, 1, |s, a| {
            s.set(c"resolve", a[0])?;
            undef(s)
        })?])?;
    s.set(c"done", done)?;
    let res = s.get(c"res")?;
    let writable = fields(
        s,
        &[
            ("autoDestroy", flag(s, false)?),
            ("write", function(s, "write", 3, 3, write)?),
            (
                "final",
                function(s, "final", 1, 1, |s, a| {
                    let res = s.get(c"res")?;
                    if s.get(c"holding")?.truthy()? || res.get(c"destroyed")?.truthy()? {
                        a[0].call_plain(&[])?;
                    } else {
                        call(res, c"end", &[a[0]])?;
                    }
                    undef(s)
                })?,
            ),
        ],
    )?;
    let sink = call(
        root(s)?,
        c"responseStream",
        &[
            res,
            writable,
            function(s, "writeHead", 1, 1, |s, a| write_head(s, a[0]))?,
        ],
    )?;
    s.set(c"sink", sink)?;
    sink.assign(c"statusCode", num(s, 200.)?)?;
    let close = function(s, "close", 0, 0, |s, _| {
        call(
            s.get(c"contexts")?,
            c"run",
            &[
                s,
                function(s, "", 0, 0, |s, _| {
                    call(s.get(c"sink")?, c"destroy", &[])?;
                    if s.get(c"holding")?.truthy()? {
                        s.set(c"holding", flag(s, false)?)?;
                        clear_timer(s)?;
                        s.set(c"responseChunks", array(s)?)?;
                        oauth_recovery::flush_events(s, true)?;
                    }
                    undef(s)
                })?,
            ],
        )
    })?;
    s.set(c"onClose", close)?;
    call(res, c"once", &[text(s, "close")?, close])?;
    call(
        sink,
        c"on",
        &[text(s, "error")?, function(s, "", 0, 0, |s, _| undef(s))?],
    )?;
    call(
        sink,
        c"once",
        &[
            text(s, "finish")?,
            function(s, "", 0, 0, |s, _| {
                clear_timer(s)?;
                s.get(c"resolve")?.call_plain(&[flag(s, true)?])
            })?,
        ],
    )?;
    call(
        sink,
        c"once",
        &[
            text(s, "close")?,
            function(s, "", 0, 0, |s, _| {
                s.get(c"resolve")?.call_plain(&[flag(s, false)?])
            })?,
        ],
    )?;
    Ok(())
}
pub(super) fn dispose(s: L<'_>) -> Result<L<'_>> {
    clear_timer(s)?;
    call(
        s.get(c"res")?,
        c"removeListener",
        &[text(s, "close")?, s.get(c"onClose")?],
    )?;
    call(
        s.get(c"contexts")?,
        c"run",
        &[
            s,
            function(s, "", 0, 0, |s, _| call(s.get(c"sink")?, c"destroy", &[]))?,
        ],
    )?;
    undef(s)
}
