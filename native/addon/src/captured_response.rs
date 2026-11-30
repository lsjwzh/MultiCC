//! Drive captured Express handlers to their response or next() boundary.
use crate::event_push_ports::util::*;

pub(crate) fn finish(s: L<'_>) -> Result<L<'_>> {
    if !s.get(c"done")?.truthy()? {
        s.set(c"done", flag(s, true)?)?;
        s.get(c"resolve")?.call_plain(&[s.get(c"reply")?])?;
    }
    s.get(c"res")
}
pub(crate) fn drive<'a>(frame: L<'a>, handler: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let next = function(frame, "next", 1, 1, |s, a| {
        if a[0].truthy()? {
            if !s.get(c"done")?.truthy()? {
                s.set(c"done", flag(s, true)?)?;
                s.get(c"reject")?.call_plain(&[a[0]])?;
            }
        } else {
            if s.get(c"markFallthrough")?.is_true()? {
                s.get(c"reply")?.set(c"fellThrough", flag(s, true)?)?;
            }
            finish(s)?;
        }
        undef(s)
    })?;
    let execute = || {
        let returned = handler.call_plain(&[req, res, next])?;
        if returned.truthy()? && callable(returned.get(c"then")?)? {
            call(returned, c"catch", &[next])?;
        }
        Ok(())
    };
    if let Err(e) = execute() {
        let cause = caught_value(frame, e)?;
        if !frame.get(c"done")?.truthy()? {
            frame.set(c"done", flag(frame, true)?)?;
            frame.get(c"reject")?.call_plain(&[cause])?;
        }
    }
    frame.get(c"promise")
}

pub(crate) fn thrown(v: L<'_>) -> Result<L<'_>> {
    let val = v.optional(c"status")?;
    let status = if integer(val)? && (400.0..600.0).contains(&val.number()?) {
        val.number()?
    } else {
        500.
    };
    let fallback = if status >= 500. {
        "internal_error"
    } else {
        "request_error"
    };
    let message = if status < 500.
        && v.optional(c"safe")?.truthy()?
        && v.optional(c"message")?.kind()? == sys::ValueType::napi_string
    {
        or(v.get(c"message")?, text(v, fallback)?)?
    } else {
        text(v, fallback)?
    };
    fields(
        v,
        &[
            ("threw", flag(v, true)?),
            ("status", num(v, status)?),
            ("code", or(v.optional(c"code")?, text(v, fallback)?)?),
            ("message", message),
        ],
    )
}
