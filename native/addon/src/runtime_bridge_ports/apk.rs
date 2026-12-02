//! HTTPS redirect, byte-limit and once-only settlement policy.
use super::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(p, &[("requestText", 2, 4, request)])
}
fn failure<'a>(p: L<'a>, message: &str, code: L<'a>) -> Result<L<'a>> {
    let e = error_value(p, message)?;
    if !code.nullish()? {
        e.set(c"statusCode", code)?;
    }
    Ok(e)
}
fn reject<'a>(p: L<'a>, message: &str) -> Result<L<'a>> {
    call(
        p.global()?.get(c"Promise")?,
        c"reject",
        &[failure(p, message, null(p)?)?],
    )
}
fn request<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[2])?;
    let count = with_default(a[3], num(p, 0.)?)?;
    let Some(url) = p.catch(|| p.global()?.get(c"URL")?.construct(&[a[1]]))? else {
        return reject(p, "invalid_url");
    };
    // allowHost executes outside the Promise executor and may throw synchronously.
    if !eq(url.get(c"protocol")?, "https:")?
        || !call(options, c"allowHost", &[url.get(c"hostname")?])?.truthy()?
    {
        return reject(p, "untrusted_host");
    }
    promise(
        state(
            p,
            &[
                ("deps", a[0]),
                ("url", url),
                ("options", options),
                ("count", count),
            ],
        )?,
        execute,
    )
}
fn execute<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    callbacks(p, a)?;
    let options = p.get(c"options")?;
    let deps = p.get(c"deps")?;
    let req = call(
        deps.get(c"https")?,
        c"get",
        &[
            p.get(c"url")?.get(c"href")?,
            fields(
                p,
                &[
                    ("headers", or(options.get(c"headers")?, obj(p)?)?),
                    ("timeout", or(deps.get(c"timeoutMs")?, num(p, 5000.)?)?),
                ],
            )?,
            function(p, "", 1, 1, response)?,
        ],
    )?;
    p.set(c"request", req)?;
    call(
        req,
        c"on",
        &[
            text(p, "timeout")?,
            function(p, "", 0, 0, |p, _| {
                call(
                    p.get(c"request")?,
                    c"destroy",
                    &[failure(p, "timeout", null(p)?)?],
                )
            })?,
        ],
    )?;
    call(
        req,
        c"on",
        &[text(p, "error")?, function(p, "", 1, 1, failed)?],
    )?;
    undef(p)
}
fn finish<'a>(p: L<'a>, key: &CStr, value: L<'a>) -> Result<L<'a>> {
    if !p.get(c"settled")?.truthy()? {
        p.set(c"settled", flag(p, true)?)?;
        p.get(key)?.call_plain(&[value])?;
    }
    undef(p)
}
fn failed<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    finish(p, c"reject", a[0])
}
fn success<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    finish(p, c"resolve", a[0])
}
fn response<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let response = a[0];
    p.set(c"response", response)?;
    let status = or(response.get(c"statusCode")?, num(p, 0.)?)?.explicit_number()?;
    let options = p.get(c"options")?;
    if [301., 302., 303., 307., 308.].contains(&status) {
        let headers = response.get(c"headers")?;
        let location = if headers.truthy()? {
            response.get(c"headers")?.get(c"location")?
        } else {
            headers
        };
        if !location.truthy()? || comparison::ge(p.get(c"count")?, options.get(c"maxRedirects")?)? {
            return finish(
                p,
                c"reject",
                failure(p, "redirect_rejected", num(p, status)?)?,
            );
        }
        let Some(next) = p.catch(|| {
            p.global()?
                .get(c"URL")?
                .construct(&[location, p.get(c"url")?])?
                .get(c"href")
        })?
        else {
            return finish(
                p,
                c"reject",
                failure(p, "redirect_rejected", num(p, status)?)?,
            );
        };
        optional_call(response, c"resume", &[])?;
        let next = request(
            p,
            &mut [
                p.get(c"deps")?,
                next,
                options,
                add_number(p.get(c"count")?, 1.)?,
            ],
        )?;
        call(
            next,
            c"then",
            &[
                function(p, "", 1, 1, success)?,
                function(p, "", 1, 1, failed)?,
            ],
        )?;
        return undef(p);
    }
    if status != 200. {
        optional_call(response, c"resume", &[])?;
        return finish(
            p,
            c"reject",
            failure(p, "unexpected_status", num(p, status)?)?,
        );
    }
    let headers = response.get(c"headers")?;
    let declared = if headers.truthy()? {
        response.get(c"headers")?.get(c"content-length")?
    } else {
        headers
    }
    .explicit_number()?;
    if declared.is_finite() && comparison::gt(num(p, declared)?, options.get(c"maxBytes")?)? {
        optional_call(response, c"destroy", &[])?;
        return finish(p, c"reject", failure(p, "response_too_large", null(p)?)?);
    }
    p.set(c"body", text(p, "")?)?;
    p.set(c"bytes", num(p, 0.)?)?;
    optional_call(response, c"setEncoding", &[text(p, "utf8")?])?;
    call(
        response,
        c"on",
        &[text(p, "data")?, function(p, "", 1, 1, data)?],
    )?;
    call(
        response,
        c"on",
        &[
            text(p, "end")?,
            function(p, "", 0, 0, |p, _| finish(p, c"resolve", p.get(c"body")?))?,
        ],
    )?;
    call(
        response,
        c"on",
        &[text(p, "error")?, function(p, "", 1, 1, failed)?],
    )?;
    undef(p)
}
fn data<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"settled")?.truthy()? {
        return undef(p);
    }
    let value = string(a[0])?;
    let bytes = p.get(c"bytes")?.number()?
        + call(p.global()?.get(c"Buffer")?, c"byteLength", &[value])?.number()?;
    p.set(c"bytes", num(p, bytes)?)?;
    if comparison::gt(num(p, bytes)?, p.get(c"options")?.get(c"maxBytes")?)? {
        optional_call(p.get(c"response")?, c"destroy", &[])?;
        return finish(p, c"reject", failure(p, "response_too_large", null(p)?)?);
    }
    p.set(c"body", cat(p, &[p.get(c"body")?, value])?)?;
    undef(p)
}
