//! Bark acknowledgement transport; Node supplies only HTTP stream handles.
use super::util::*;
fn result<'a>(p: L<'a>, ok: bool, error: Option<&str>) -> Result<L<'a>> {
    let value = fields(p, &[("ok", flag(p, ok)?)])?;
    if let Some(error) = error {
        value.set(c"error", text(p, error)?)?;
    }
    Ok(value)
}
fn finish<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if !p.get(c"settled")?.truthy()? {
        p.set(c"settled", flag(p, true)?)?;
        p.global()?
            .get(c"clearTimeout")?
            .call_plain(&[p.get(c"timer")?])?;
        p.get(c"resolve")?.call_plain(&[value])?;
    }
    undef(p)
}
pub(super) fn deliver<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let frame = fields(
        p,
        &[
            ("ports", root(p)?),
            ("url", a[0]),
            ("title", a[1]),
            ("body", a[2]),
            ("link", a[3]),
        ],
    )?;
    let executor = function(frame, "", 1, 1, |p, a| {
        p.set(c"resolve", a[0])?;
        let target = p.catch(|| {
            let target = p.global()?.get(c"URL")?.construct(&[p.get(c"url")?])?;
            let encode = p.global()?.get(c"encodeURIComponent")?;
            target.assign(
                c"pathname",
                cat(
                    p,
                    &[
                        replace(target.get(c"pathname")?, r"/$", "", "")?,
                        text(p, "/")?,
                        encode.call_plain(&[p.get(c"title")?])?,
                        text(p, "/")?,
                        encode.call_plain(&[p.get(c"body")?])?,
                    ],
                )?,
            )?;
            call(
                target.get(c"searchParams")?,
                c"set",
                &[text(p, "group")?, text(p, "multicc")?],
            )?;
            call(
                target.get(c"searchParams")?,
                c"set",
                &[text(p, "url")?, or(p.get(c"link")?, text(p, "")?)?],
            )?;
            Ok(target)
        })?;
        let Some(target) = target else {
            p.get(c"resolve")?
                .call_plain(&[result(p, false, Some("invalid_bark_address"))?])?;
            return undef(p);
        };
        p.set(c"target", target)?;
        p.set(c"settled", flag(p, false)?)?;
        p.set(c"request", undef(p)?)?;
        let timeout = function(p, "", 0, 0, |p, _| {
            finish(p, result(p, false, Some("timeout"))?)?;
            let request = p.get(c"request")?;
            if !request.nullish()? {
                call(request, c"destroy", &[])?;
            }
            undef(p)
        })?;
        p.set(
            c"timer",
            p.global()?
                .get(c"setTimeout")?
                .call_plain(&[timeout, num(p, 8000.)?])?,
        )?;
        let sent = p.catch(|| {
            let transport = root(p)?.get(if eq(target.get(c"protocol")?, "https:")? {
                c"https"
            } else {
                c"http"
            })?;
            let request = call(
                transport,
                c"get",
                &[target, function(p, "", 1, 1, response)?],
            )?;
            p.set(c"request", request)?;
            call(
                request,
                c"on",
                &[
                    text(p, "error")?,
                    function(p, "", 0, 0, |p, _| {
                        finish(p, result(p, false, Some("network_error"))?)
                    })?,
                ],
            )?;
            undef(p)
        })?;
        if sent.is_none() {
            finish(p, result(p, false, Some("network_error"))?)?;
        }
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn response<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let response = a[0];
    let f = fields(
        p,
        &[("owner", p), ("response", response), ("data", text(p, "")?)],
    )?;
    call(
        response,
        c"on",
        &[
            text(p, "data")?,
            function(f, "", 1, 1, |f, a| {
                let data = cat(f, &[f.get(c"data")?, call(a[0], c"toString", &[])?])?;
                f.set(c"data", data)?;
                if length(data)? > 65536 {
                    let p = f.get(c"owner")?;
                    finish(p, result(p, false, Some("invalid_response"))?)?;
                    call(p.get(c"request")?, c"destroy", &[])?;
                }
                undef(f)
            })?,
        ],
    )?;
    call(
        response,
        c"on",
        &[
            text(p, "error")?,
            function(p, "", 0, 0, |p, _| {
                finish(p, result(p, false, Some("network_error"))?)
            })?,
        ],
    )?;
    call(
        response,
        c"on",
        &[
            text(p, "end")?,
            function(f, "", 0, 0, |f, _| {
                let p = f.get(c"owner")?;
                let response = f.get(c"response")?;
                let code = f
                    .catch(|| parse(f.get(c"data")?)?.get(c"code"))?
                    .unwrap_or(undef(f)?);
                let ok = response.get(c"statusCode")?.number()? >= 200.
                    && response.get(c"statusCode")?.number()? < 300.
                    && code.is_number(200.)?;
                finish(
                    p,
                    result(p, ok, if ok { None } else { Some("bark_rejected") })?,
                )
            })?,
        ],
    )?;
    undef(p)
}
