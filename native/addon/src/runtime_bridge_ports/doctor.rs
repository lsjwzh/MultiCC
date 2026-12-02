//! Doctor HTTP request lifetime, cancellation and UTF-16 response limit.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    methods(p, &[("createPost", 1, create)])
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    function(state(p, &[("decode", a[0])])?, "postJson", 5, 5, post)
}
fn post<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    promise(
        state(
            p,
            &[
                ("decode", p.get(c"decode")?),
                ("target", a[0]),
                ("body", a[1]),
                ("headers", a[2]),
                ("timeout", a[3]),
                ("signal", a[4]),
            ],
        )?,
        execute,
    )
}
fn execute<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    callbacks(p, a)?;
    let target = p.get(c"target")?;
    let url = p.catch(|| p.global()?.get(c"URL")?.construct(&[target.get(c"url")?]))?;
    let Some(url) = url else {
        let message = cat(
            p,
            &[
                text(p, "Doctor Provider URL 无效：")?,
                or(target.get(c"url")?, text(p, "")?)?,
            ],
        )?;
        return p
            .get(c"reject")?
            .call_plain(&[p.global()?.get(c"Error")?.construct(&[message])?]);
    };
    let secure = eq(url.get(c"protocol")?, "https:")?;
    let req = call(
        require(p, if secure { "node:https" } else { "node:http" })?,
        c"request",
        &[
            fields(
                p,
                &[
                    ("hostname", url.get(c"hostname")?),
                    (
                        "port",
                        or(url.get(c"port")?, num(p, if secure { 443. } else { 80. })?)?,
                    ),
                    (
                        "path",
                        cat(p, &[url.get(c"pathname")?, url.get(c"search")?])?,
                    ),
                    ("method", text(p, "POST")?),
                    ("headers", p.get(c"headers")?),
                ],
            )?,
            function(p, "", 1, 1, response)?,
        ],
    )?;
    p.set(c"request", req)?;
    let abort = function(p, "onAbort", 0, 0, abort)?;
    p.set(c"onAbort", abort)?;
    call(
        req,
        c"on",
        &[text(p, "error")?, function(p, "finish", 2, 2, finish)?],
    )?;
    let signal = p.get(c"signal")?;
    if signal.truthy()? {
        if signal.get(c"aborted")?.truthy()? {
            return self::abort(p, &mut []);
        }
        call(signal, c"addEventListener", &[text(p, "abort")?, abort])?;
    }
    p.set(c"timer", timer(p, timeout, p.get(c"timeout")?)?)?;
    call(req, c"end", &[stringify(p.get(c"body")?)?])?;
    undef(p)
}
fn finish<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"settled")?.truthy()? {
        return undef(p);
    }
    p.set(c"settled", flag(p, true)?)?;
    clear_timer(p, c"timer")?;
    let signal = p.get(c"signal")?;
    if signal.truthy()? {
        call(
            signal,
            c"removeEventListener",
            &[text(p, "abort")?, p.get(c"onAbort")?],
        )?;
    }
    if a[0].truthy()? {
        p.get(c"reject")?.call_plain(&[a[0]])?;
    } else {
        p.get(c"resolve")?.call_plain(&[a[1]])?;
    }
    undef(p)
}
fn abort<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let e = error_value(p, "cancelled")?;
    e.set(c"cancelled", flag(p, true)?)?;
    finish(p, &mut [e, undef(p)?])?;
    call(p.get(c"request")?, c"destroy", &[e])?;
    undef(p)
}
fn timeout<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let e = error_value(p, "timeout")?;
    finish(p, &mut [e, undef(p)?])?;
    call(p.get(c"request")?, c"destroy", &[e])?;
    undef(p)
}
fn response<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let response = a[0];
    p.set(c"response", response)?;
    p.set(c"data", text(p, "")?)?;
    call(response, c"setEncoding", &[text(p, "utf8")?])?;
    call(
        response,
        c"on",
        &[text(p, "data")?, function(p, "", 1, 1, data)?],
    )?;
    call(
        response,
        c"on",
        &[
            text(p, "aborted")?,
            function(p, "", 0, 0, |p, _| {
                finish(
                    p,
                    &mut [error_value(p, "Doctor response disconnected")?, undef(p)?],
                )
            })?,
        ],
    )?;
    call(
        response,
        c"on",
        &[text(p, "end")?, function(p, "", 0, 0, end)?],
    )?;
    undef(p)
}
fn data<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let data = numeric_left_add(p.get(c"data")?, a[0])?;
    p.set(c"data", data)?;
    // Read JS string.length: this is UTF-16 code units, not UTF-8 bytes.
    if data.get(c"length")?.number()? > 16. * 1024. * 1024. {
        let e = error_value(p, "Doctor response too large")?;
        finish(p, &mut [e, undef(p)?])?;
        call(p.get(c"request")?, c"destroy", &[e])?;
    }
    undef(p)
}
fn end<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    // Late end events still call decode; only finish is guarded.
    let run = || {
        let response = p.get(c"response")?;
        let result = p.get(c"decode")?.call_plain(&[
            p.get(c"target")?,
            response.get(c"statusCode")?,
            response.get(c"headers")?.get(c"content-type")?,
            p.get(c"data")?,
        ])?;
        finish(p, &mut [null(p)?, result])
    };
    match run() {
        Ok(value) => Ok(value),
        Err(e) => finish(p, &mut [caught_value(p, e)?, undef(p)?]),
    }
}
