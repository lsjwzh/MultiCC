use super::*;

fn has_charset(v: L<'_>) -> Result<bool> {
    call(regex(v, r";\s*charset\s*=", "i")?, c"test", &[v])?.truthy()
}
pub(super) fn charset(v: L<'_>) -> Result<L<'_>> {
    let raw = string(or(v, text(v, "")?)?)?;
    if has_charset(raw)? {
        return Ok(raw);
    }
    let base = call(
        call(
            call(raw, c"split", &[text(v, ";")?])?.element(0)?,
            c"trim",
            &[],
        )?,
        c"toLowerCase",
        &[],
    )?;
    if call(base, c"startsWith", &[text(v, "text/")?])?.truthy()?
        || base.is_string("application/javascript")?
        || base.is_string("application/json")?
    {
        cat(v, &[raw, text(v, "; charset=utf-8")?])
    } else {
        Ok(raw)
    }
}
pub(super) fn mime(v: L<'_>) -> Result<L<'_>> {
    let raw = string(or(v, text(v, "")?)?)?;
    for (ext, kind) in [
        ("text", "text/plain"),
        ("html", "text/html"),
        ("json", "application/json"),
        ("xml", "text/xml"),
    ] {
        if raw.is_string(ext)? {
            return charset(text(v, kind)?);
        }
    }
    charset(raw)
}
fn finish(s: L<'_>) -> Result<L<'_>> {
    if !s.get(c"done")?.truthy()? {
        s.set(c"done", flag(s, true)?)?;
        s.get(c"resolve")?.call_plain(&[s.get(c"reply")?])?;
    }
    s.get(c"res")
}
fn header<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let reply = s.get(c"reply")?;
    let name = string(a[0])?;
    if call(name, c"toLowerCase", &[])?.is_string("content-type")? {
        reply.set(c"contentType", charset(a[1])?)?
    } else {
        push(reply.get(c"headers")?, array_of(s, &[name, string(a[1])?])?)?;
    }
    s.get(c"res")
}
fn send_body<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let reply = s.get(c"reply")?;
    let body = a[0];
    if call(s.global()?.get(c"Buffer")?, c"isBuffer", &[body])?.truthy()? {
        return Err(
            error_value(s, "release-history host does not relay binary bodies")?.throw_error(),
        );
    }
    reply.set(c"body", with_default(body, null(s)?)?)?;
    let mime = reply.get(c"contentType")?;
    if body.kind()? == sys::ValueType::napi_string && mime.truthy()? && !has_charset(mime)? {
        reply.set(
            c"contentType",
            cat(s, &[mime, text(s, "; charset=utf-8")?])?,
        )?
    }
    finish(s)
}
fn response(s: L<'_>) -> Result<L<'_>> {
    let res = methods(
        s,
        &[
            ("status", 1, |s, a| {
                s.get(c"reply")?.set(c"status", a[0])?;
                s.get(c"res")
            }),
            ("set", 2, header),
            ("setHeader", 2, header),
            ("type", 1, |s, a| {
                s.get(c"reply")?.set(c"contentType", mime(a[0])?)?;
                s.get(c"res")
            }),
            ("json", 1, |s, a| {
                s.get(c"reply")?
                    .set(c"body", with_default(a[0], null(s)?)?)?;
                finish(s)
            }),
            ("send", 1, send_body),
            ("sendStatus", 1, |s, a| {
                let reply = s.get(c"reply")?;
                reply.set(c"status", a[0])?;
                reply.set(c"contentType", mime(text(s, "text")?)?)?;
                let code = s.get(c"codes")?.get_key(string(a[0])?)?;
                reply.set(c"body", or(code, string(a[0])?)?)?;
                finish(s)
            }),
            ("end", 1, |s, a| {
                let reply = s.get(c"reply")?;
                if a[0].undefined()? {
                    reply.set(c"bare", flag(s, true)?)?
                } else {
                    reply.set(c"body", a[0])?
                }
                finish(s)
            }),
            ("redirect", 2, |s, a| {
                let reply = s.get(c"reply")?;
                let has = a[0].kind()? == sys::ValueType::napi_number;
                let code = if has { a[0] } else { num(s, 302.)? };
                reply.set(c"status", code)?;
                reply.set(
                    c"redirect",
                    fields(
                        s,
                        &[
                            ("status", code),
                            ("location", string(if has { a[1] } else { a[0] })?),
                        ],
                    )?,
                )?;
                finish(s)
            }),
        ],
    )?;
    res.set(c"headersSent", flag(s, false)?)?;
    s.set(c"res", res)?;
    Ok(res)
}
pub(super) fn run<'a>(p: L<'a>, handler: L<'a>, req: L<'a>) -> Result<L<'a>> {
    let frame = call(p.global()?.get(c"Promise")?, c"withResolvers", &[])?;
    frame.set(c"codes", p.get(c"statusCodes")?)?;
    frame.set(
        c"reply",
        fields(
            p,
            &[
                ("status", num(p, 200.)?),
                ("body", null(p)?),
                ("headers", array(p)?),
            ],
        )?,
    )?;
    let res = response(frame)?;
    let next = function(frame, "next", 1, 1, |s, a| {
        if a[0].truthy()? {
            if !s.get(c"done")?.truthy()? {
                s.set(c"done", flag(s, true)?)?;
                s.get(c"reject")?.call_plain(&[a[0]])?;
            }
        } else {
            s.get(c"reply")?.set(c"fellThrough", flag(s, true)?)?;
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
        let cause = caught_value(p, e)?;
        if !frame.get(c"done")?.truthy()? {
            frame.set(c"done", flag(p, true)?)?;
            frame.get(c"reject")?.call_plain(&[cause])?;
        }
    }
    frame.get(c"promise")
}

pub(super) fn thrown(v: L<'_>) -> Result<L<'_>> {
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
