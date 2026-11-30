use super::*;

fn visit_strings<'a>(value: L<'a>, f: &mut impl FnMut(L<'a>) -> Result<()>) -> Result<()> {
    if value.kind()? == sys::ValueType::napi_string {
        return f(value);
    }
    if value.is_array()? {
        return value.for_each(|item| visit_strings(item, f));
    }
    if object(value)? {
        return values(value)?.for_each(|item| visit_strings(item, f));
    }
    Ok(())
}

pub(super) fn names_for_http(args: L<'_>) -> Result<L<'_>> {
    let names = set(args)?;
    let pattern = regex(args, PLACEHOLDER, "g")?;
    let mut collect = |part: L<'_>| -> Result<()> {
        if part.kind()? == sys::ValueType::napi_string {
            call(part, c"matchAll", &[pattern])?.for_each(|capture| {
                call(names, c"add", &[capture.element(1)?])?;
                Ok(())
            })?;
        }
        Ok(())
    };
    collect(args.optional(c"url")?)?;
    collect(args.optional(c"body")?)?;
    let headers = args.optional(c"headers")?;
    if headers.truthy()? {
        values(headers)?.for_each(&mut collect)?;
    }
    visit_strings(args.optional(c"json")?, &mut collect)?;
    list(names)
}

fn substitute<'a>(value: L<'a>, vars: L<'a>, encode: bool) -> Result<L<'a>> {
    let f = function(vars, "substitute", 2, 2, move |vars, a| {
        let value = get(vars, a[1])?;
        if encode {
            vars.global()?
                .get(c"encodeURIComponent")?
                .call_plain(&[value])
        } else {
            Ok(value)
        }
    })?;
    call(value, c"replace", &[regex(value, PLACEHOLDER, "g")?, f])
}
fn expanded_json<'a>(value: L<'a>, vars: L<'a>) -> Result<L<'a>> {
    if value.kind()? == sys::ValueType::napi_string {
        return substitute(value, vars, false);
    }
    if value.is_array()? {
        let values = array(value)?;
        value.for_each(|v| push(values, expanded_json(v, vars)?))?;
        return Ok(values);
    }
    if object(value)? {
        let out = obj(value)?;
        entries(value)?.for_each(|pair| {
            out.define_key(pair.element(0)?, expanded_json(pair.element(1)?, vars)?)
        })?;
        return Ok(out);
    }
    Ok(value)
}

fn validate<'a>(p: L<'a>, args: L<'a>) -> Result<(L<'a>, L<'a>, f64)> {
    reject_unknown(
        p,
        args,
        &[
            "method",
            "url",
            "headers",
            "body",
            "json",
            "timeout_seconds",
        ],
    )?;
    let method = call(
        string(or(args.get(c"method")?, text(p, "GET")?)?)?,
        c"toUpperCase",
        &[],
    )?;
    if !["GET", "POST", "PUT", "PATCH", "DELETE"].contains(&s(method)?.as_str()) {
        return invalid(p, "method must be one of GET, POST, PUT, PATCH, DELETE");
    }
    let url = args.get(c"url")?;
    if url.kind()? != sys::ValueType::napi_string || !url.truthy()? {
        return invalid(p, "url is required");
    }
    let body = args.get(c"body")?;
    let json = args.get(c"json")?;
    if !body.undefined()? && !json.undefined()? {
        return invalid(p, "pass either body or json, not both");
    }
    if !body.undefined()?
        && (body.kind()? != sys::ValueType::napi_string || length(body)? > 1024 * 1024)
    {
        return invalid(p, "body must be a string up to 1048576 characters");
    }
    if !json.undefined()? && !object(json)? {
        return invalid(p, "json must be an object or array");
    }
    let headers = args.get(c"headers")?;
    if !headers.undefined()? && (!object(headers)? || headers.is_array()?) {
        return invalid(p, "headers must be an object of strings");
    }
    let templates = entries(or(headers, obj(p)?)?)?;
    templates.for_each(|pair| {
        let key = pair.element(0)?;
        let name = s(key)?;
        if !matches(key, r"^[!#$%&'*+.^_`|~0-9A-Za-z-]+$")?
            || pair.element(1)?.kind()? != sys::ValueType::napi_string
        {
            return invalid(p, &format!("invalid header {name}"));
        }
        if ["host", "content-length", "connection", "transfer-encoding"]
            .contains(&name.to_ascii_lowercase().as_str())
        {
            return invalid(p, &format!("header {name} is managed by the host"));
        }
        Ok(())
    })?;
    let seconds = timeout(p, args, 60., 120)?;
    let m = call(
        regex(p, r"^(https?)://([^/?#]*)(.*)$", "is")?,
        c"exec",
        &[url],
    )?;
    if !m.truthy()? {
        return invalid(p, "url must start with https:// (or http:// for loopback)");
    }
    if s(m.element(2)?)?.contains("{{") {
        return invalid(p, "a secret placeholder is not allowed in the url host");
    }
    Ok((method, templates, seconds))
}

pub(super) fn execute<'a>(state: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(state, || {
        let p = state.get(c"tools")?;
        let args = default_object(state.get(c"args")?)?;
        let (method, templates, seconds) = validate(p, args)?;
        let names = names_for_http(args)?;
        if length(names)? == 0 {
            return tool_error(p,"no_secret_placeholder","use {{secret:NAME}} in a header value, the url, the body or the json; this tool only exists to send a vault secret",400);
        }
        if length(names)? > 16 {
            return invalid(p, "too many secret placeholders");
        }
        let secrets = resolve_entries(p, names)?;
        let vars = map(p)?;
        secrets.for_each(|entry| put(vars, entry.get(c"name")?, entry.get(c"value")?))?;
        let redactor = redaction::redactor(p, secrets)?;
        let url = substitute(args.get(c"url")?, vars, true)?;
        let Some(parsed) = p.catch(|| p.global()?.get(c"URL")?.construct(&[url]))? else {
            return invalid(p, "url is not valid");
        };
        if parsed.get(c"username")?.truthy()? || parsed.get(c"password")?.truthy()? {
            return invalid(p, "credentials in the url are not allowed; use a header");
        }
        let protocol = s(parsed.get(c"protocol")?)?;
        if protocol == "http:"
            && !["localhost", "127.0.0.1", "[::1]"].contains(&s(parsed.get(c"hostname")?)?.as_str())
        {
            return invalid(p, "plain http is only allowed for loopback hosts");
        }
        if protocol != "https:" && protocol != "http:" {
            return invalid(p, "url must be http(s)");
        }
        let headers = obj(p)?;
        let mut has_type = false;
        templates.for_each(|pair| {
            let key = pair.element(0)?;
            let value = substitute(pair.element(1)?, vars, false)?;
            if matches(value, r"[\r\n\x00]")? {
                return invalid(
                    p,
                    &format!(
                        "header {} resolves to a value with control characters",
                        s(key)?
                    ),
                );
            }
            has_type |= s(key)?.eq_ignore_ascii_case("content-type");
            headers.define_key(key, value)
        })?;
        let json = args.get(c"json")?;
        let raw = args.get(c"body")?;
        let body = if !json.undefined()? {
            if !has_type {
                headers.set(c"Content-Type", text(p, "application/json")?)?;
            }
            stringify(expanded_json(json, vars)?)?
        } else if !raw.undefined()? {
            substitute(raw, vars, false)?
        } else {
            undef(p)?
        };
        if !body.undefined()? && method.is_string("GET")? {
            return invalid(p, "GET cannot carry a body");
        }

        let ctor = p.global()?.get(c"AbortSignal")?;
        let timer = call(ctor, c"timeout", &[num(p, seconds * 1000.)?])?;
        let outer = state.get(c"options")?.optional(c"signal")?;
        let signal = if outer.truthy()? {
            call(ctor, c"any", &[array_of(p, &[timer, outer])?])?
        } else {
            timer
        };
        let init = fields(
            p,
            &[
                ("method", method),
                ("headers", headers),
                ("body", body),
                ("redirect", text(p, "manual")?),
                ("signal", signal),
            ],
        )?;
        let response_state = fields(
            p,
            &[
                ("tools", p),
                ("redactor", redactor),
                ("names", names),
                ("host", parsed.get(c"host")?),
                ("timer", timer),
                ("seconds", num(p, seconds)?),
                ("started", date_now(p)?),
            ],
        )?;
        let fetch = with_default(
            p.get(c"config")?.get(c"fetchImpl")?,
            root(p)?.get(c"fetch")?,
        )?;
        let work = async_result(p, || {
            fetch.call_plain(&[call(parsed, c"toString", &[])?, init])
        })?;
        call(
            work,
            c"then",
            &[
                function(response_state, "response", 1, 1, response)?,
                function(response_state, "failed", 1, 1, failed)?,
            ],
        )
    })
}
fn failed<'a>(st: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let timed_out = st.get(c"timer")?.get(c"aborted")?.truthy()?;
    let reason = if timed_out {
        format!("no response within {}s", s(st.get(c"seconds")?)?)
    } else {
        let message = s(a[0].optional(c"message")?)?;
        let cause = a[0].optional(c"cause")?.optional(c"message")?;
        if cause.truthy()? {
            format!("{message}: {}", s(cause)?)
        } else {
            message
        }
    };
    let masked = call(st.get(c"redactor")?, c"redact", &[text(st, &reason)?])?;
    tool_error(
        st.get(c"tools")?,
        if timed_out {
            "http_timeout"
        } else {
            "http_request_failed"
        },
        &s(masked)?,
        502,
    )
}
fn response<'a>(st: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = st.get(c"tools")?;
    let response = a[0];
    let headers = response.get(c"headers")?;
    let masked = obj(p)?;
    let redactor = st.get(c"redactor")?;
    call(headers, c"entries", &[])?.for_each(|pair| {
        masked.define_key(
            pair.element(0)?,
            call(redactor, c"redact", &[pair.element(1)?])?,
        )
    })?;
    let content = or(
        call(headers, c"get", &[text(p, "content-type")?])?,
        text(p, "")?,
    )?;
    let status = response.get(c"status")?;
    let result = fields(
        p,
        &[
            ("ok", flag(p, true)?),
            ("status", status),
            (
                "status_text",
                or(response.get(c"statusText")?, text(p, "")?)?,
            ),
            ("host", st.get(c"host")?),
            (
                "duration_ms",
                num(p, date_now(p)?.number()? - st.get(c"started")?.number()?)?,
            ),
            ("headers", masked),
            ("secrets_used", st.get(c"names")?),
        ],
    )?;
    if (300. ..400.).contains(&status.number()?)
        && call(headers, c"get", &[text(p, "location")?])?.truthy()?
    {
        result.set(c"note",text(p,"Redirect not followed (secrets are never replayed to another URL). Call again with the Location target if intended.")?)?;
    }
    let textual = regex(
        p,
        r"^(text/|application/(json|[\w.+-]*\+json|xml|[\w.+-]*\+xml|javascript|x-www-form-urlencoded|x-ndjson))",
        "i",
    )?;
    if call(textual, c"test", &[content])?.truthy()?
        || (!content.truthy()? && !status.is_number(204.)?)
    {
        let collector = redaction::collector(p, num(p, COLLECT_CAP)?)?;
        let done = fields(
            p,
            &[
                ("result", result),
                ("collector", collector),
                ("redactor", redactor),
            ],
        )?;
        then(
            root(p)?
                .get(c"readBody")?
                .call_plain(&[response, collector])?,
            done,
            |done, _| {
                let (body, cut) =
                    redaction::finish(done.get(c"collector")?, done.get(c"redactor")?, 256 * 1024)?;
                let result = done.get(c"result")?;
                result.set(c"body", body)?;
                result.set(c"truncated", cut)?;
                Ok(result)
            },
        )
    } else {
        result.set(c"body", text(p, "")?)?;
        let reason = cat(
            p,
            &[
                text(p, "non-text content-type \"")?,
                or(content, text(p, "unknown")?)?,
                text(p, "\"")?,
            ],
        )?;
        result.set(c"body_omitted", call(redactor, c"redact", &[reason])?)?;
        then(
            root(p)?.get(c"dropBody")?.call_plain(&[response])?,
            result,
            constant,
        )
    }
}
