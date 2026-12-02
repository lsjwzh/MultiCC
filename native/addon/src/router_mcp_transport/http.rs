use super::*;

pub(super) fn bridge<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let vars = p.get(c"process")?.get(c"env")?;
        let base = replace(
            string(or(vars.get(c"MULTICC_BASE_URL")?, text(p, "")?)?)?,
            "/+$",
            "",
            "",
        )?;
        let capability = vars.get(c"MULTICC_ROUTER_CAPABILITY")?;
        if !base.truthy()? || !capability.truthy()? {
            return Err(error_value(p, "MultiCC router environment is unavailable")?.throw_error());
        }
        let name = p
            .global()?
            .get(c"encodeURIComponent")?
            .call_plain(&[a[0]])?;
        let url = cat(p, &[base, text(p, "/api/internal/router-tools/")?, name])?;
        let headers = fields(
            p,
            &[
                ("content-type", text(p, "application/json")?),
                ("x-multicc-router-capability", capability),
            ],
        )?;
        let body = stringify(fields(p, &[("arguments", or(a[1], obj(p)?)?)])?)?;
        let request = fields(
            p,
            &[
                ("method", text(p, "POST")?),
                ("headers", headers),
                ("body", body),
                ("signal", a[2]),
            ],
        )?;
        let fetch = p.global()?.get(c"fetch")?;
        then(fetch.call_plain(&[url, request])?, a[3], decode)
    })
}

fn decode<'a>(progress: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let response = a[0];
    let content_type = call(
        response.get(c"headers")?,
        c"get",
        &[text(response, "content-type")?],
    )?;
    let content_type = call(
        string(or(content_type, text(response, "")?)?)?,
        c"toLowerCase",
        &[],
    )?;
    if call(
        content_type,
        c"includes",
        &[text(response, "application/x-ndjson")?],
    )?
    .truthy()?
    {
        return stream(response, progress);
    }
    let body = async_result(response, || call(response, c"json", &[]))?;
    then(
        recover(body, response, |p, _| null(p))?,
        response,
        finish_json,
    )
}

fn finish_json<'a>(response: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let payload = a[0];
    if !response.get(c"ok")?.truthy()? {
        let code = payload.optional(c"code")?;
        let code = if code.kind()? == sys::ValueType::napi_string {
            code
        } else {
            text(response, "router_error")?
        };
        let detail = if payload.truthy()? {
            or(payload.get(c"error")?, payload.get(c"message")?)?
        } else {
            payload
        };
        let message = if detail.truthy()? {
            cat(response, &[code, text(response, ": ")?, detail])?
        } else {
            code
        };
        return Err(
            router_error(response, message, code, payload.optional(c"retryable")?)?.throw_error(),
        );
    }
    if payload.truthy()? && own(payload, text(response, "result")?)? {
        payload.get(c"result")
    } else {
        Ok(payload)
    }
}

fn router_error<'a>(p: L<'a>, message: L<'a>, code: L<'a>, retryable: L<'a>) -> Result<L<'a>> {
    let error = p.global()?.get(c"Error")?.construct(&[message])?;
    error.set(c"code", code)?;
    error.set(c"retryable", retryable)?;
    Ok(error)
}

fn stream<'a>(response: L<'a>, progress: L<'a>) -> Result<L<'a>> {
    let body = response.get(c"body")?;
    if !body.truthy()? {
        return Err(error_value(response, "router stream ended without a body")?.throw_error());
    }
    let state = fields(
        response,
        &[
            ("reader", call(body, c"getReader", &[])?),
            (
                "decoder",
                response.global()?.get(c"TextDecoder")?.construct(&[])?,
            ),
            ("buffer", text(response, "")?),
            ("result", undef(response)?),
            ("progress", progress),
        ],
    )?;
    read_chunk(state)
}

fn read_chunk(p: L<'_>) -> Result<L<'_>> {
    then(call(p.get(c"reader")?, c"read", &[])?, p, |p, a| {
        let chunk = a[0];
        let done = chunk.get(c"done")?.truthy()?;
        let bytes = chunk.get(c"value")?;
        let bytes = if bytes.truthy()? {
            bytes
        } else {
            p.global()?.get(c"Uint8Array")?.construct(&[])?
        };
        let options = fields(p, &[("stream", flag(p, !done)?)])?;
        let decoded = call(p.get(c"decoder")?, c"decode", &[bytes, options])?;
        let text_chunk = cat(p, &[p.get(c"buffer")?, decoded])?;
        let lines = call(text_chunk, c"split", &[text(p, "\n")?])?;
        let tail = or(call(lines, c"pop", &[])?, text(p, "")?)?;
        p.set(c"buffer", tail)?;
        lines.for_each(|line| frame(p, line))?;
        if !done {
            return read_chunk(p);
        }
        frame(p, tail)?;
        let result = p.get(c"result")?;
        if result.undefined()? {
            return Err(error_value(p, "router stream ended without a result")?.throw_error());
        }
        Ok(result)
    })
}

fn frame<'a>(p: L<'a>, line: L<'a>) -> Result<()> {
    if !call(line, c"trim", &[])?.truthy()? {
        return Ok(());
    }
    let value = parse(line)?;
    let kind = value.get(c"type")?;
    if kind.is_string("progress")? {
        let progress = p.get(c"progress")?;
        if !progress.nullish()? {
            progress.call_plain(&[or(value.get(c"progress")?, obj(p)?)?])?;
        }
    } else if kind.is_string("result")? {
        p.set(c"result", value.get(c"result")?)?;
    } else if kind.is_string("error")? {
        let code = or(value.get(c"code")?, text(p, "router_error")?)?;
        return Err(router_error(
            p,
            or(value.get(c"message")?, code)?,
            code,
            value.get(c"retryable")?,
        )?
        .throw_error());
    }
    Ok(())
}
