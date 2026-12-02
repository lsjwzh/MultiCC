use super::*;

pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[2])?;
    let vars = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let timeout = with_default(options.get(c"timeoutMs")?, num(p, 21660000.)?)?;
    let grace = with_default(options.get(c"shutdownGraceMs")?, num(p, 1000.)?)?;
    let child = p.get(c"spawn")?.call_plain(&[
        a[0],
        array_of(p, &[a[1]])?,
        fields(
            p,
            &[
                ("env", vars),
                ("stdio", strings(p, &["pipe", "pipe", "pipe"])?),
                ("windowsHide", flag(p, true)?),
            ],
        )?,
    ])?;
    let lines = p
        .get(c"createInterface")?
        .call_plain(&[fields(p, &[("input", child.get(c"stdout")?)])?])?;
    let client = fields(
        p,
        &[
            ("child", child),
            ("lines", lines),
            ("pending", map(p)?),
            ("sequence", num(p, 0.)?),
            ("closed", flag(p, false)?),
            ("disposed", flag(p, false)?),
            ("killTimer", undef(p)?),
            ("timeout", timeout),
            ("grace", grace),
        ],
    )?;
    call(child.get(c"stderr")?, c"resume", &[])?;
    for (source, event, error) in [
        (child, "error", "MultiCC router could not start"),
        (child, "exit", "MultiCC router exited"),
        (child.get(c"stdin")?, "error", "MultiCC router input closed"),
    ] {
        let ended = function(client, "", 0, 0, move |p, _| {
            finish_all(p, error_value(p, error)?)?;
            undef(p)
        })?;
        call(source, c"on", &[text(p, event)?, ended])?;
    }
    call(
        child,
        c"on",
        &[
            text(p, "close")?,
            function(client, "", 0, 0, |p, _| {
                clear_timer(p, p.get(c"killTimer")?)?;
                undef(p)
            })?,
        ],
    )?;
    call(
        lines,
        c"on",
        &[text(p, "line")?, function(client, "", 1, 1, receive)?],
    )?;
    defaulted_methods(
        client,
        &[
            ("request", 2, 3, request),
            ("initialize", 0, 0, initialize),
            ("close", 0, 0, close),
        ],
    )
}

fn send<'a>(p: L<'a>, message: L<'a>) -> Result<L<'a>> {
    if p.get(c"closed")?.truthy()? {
        return Err(error_value(p, "MultiCC router is closed")?.throw_error());
    }
    let json = fields(p, &[("jsonrpc", text(p, "2.0")?)])?;
    json.spread_from(message)?;
    let line = cat(p, &[stringify(json)?, text(p, "\n")?])?;
    call(p.get(c"child")?.get(c"stdin")?, c"write", &[line])?;
    undef(p)
}

fn finish_all<'a>(p: L<'a>, error: L<'a>) -> Result<()> {
    p.set(c"closed", flag(p, true)?)?;
    let pending = p.get(c"pending")?;
    call(pending, c"values", &[])?.for_each(|item| {
        call(item, c"reject", &[error])?;
        Ok(())
    })?;
    clear(pending)
}

fn receive<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if let Some(message) = p.catch(|| parse(a[0]))? {
        let item = get(p.get(c"pending")?, message.get(c"id")?)?;
        if item.truthy()? {
            let error = message.get(c"error")?;
            if error.truthy()? {
                let message = or(
                    error.get(c"message")?,
                    text(p, "MultiCC router request failed")?,
                )?;
                let error = p.global()?.get(c"Error")?.construct(&[message])?;
                return call(item, c"reject", &[error]);
            }
            return call(item, c"resolve", &[message.get(c"result")?]);
        }
    }
    undef(p)
}

fn reject<'a>(p: L<'a>, reason: &str) -> Result<L<'a>> {
    call(
        p.global()?.get(c"Promise")?,
        c"reject",
        &[error_value(p, reason)?],
    )
}

fn request<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[2])?;
    let signal = options.get(c"signal")?;
    let timeout = with_default(options.get(c"timeout")?, p.get(c"timeout")?)?;
    if p.get(c"closed")?.truthy()? {
        return reject(p, "MultiCC router is closed");
    }
    if signal.optional(c"aborted")?.truthy()? {
        return reject(p, "MultiCC tool cancelled");
    }
    let id = num(p, p.get(c"sequence")?.number()? + 1.)?;
    p.set(c"sequence", id)?;
    let request = fields(
        p,
        &[
            ("client", p),
            ("id", id),
            ("signal", signal),
            ("timeout", timeout),
            (
                "message",
                fields(p, &[("id", id), ("method", a[0]), ("params", a[1])])?,
            ),
        ],
    )?;
    promise(request, |p, a| {
        let abort = function(p, "abort", 0, 0, |p, _| cancel(p, "MultiCC tool cancelled"))?;
        p.set(c"abort", abort)?;
        let expired = function(p, "", 0, 0, |p, _| {
            cancel(p, "MultiCC router request timed out")
        })?;
        p.set(
            c"timer",
            p.global()?
                .get(c"setTimeout")?
                .call_plain(&[expired, p.get(c"timeout")?])?,
        )?;
        let client = p.get(c"client")?;
        let pending = client.get(c"pending")?;
        let id = p.get(c"id")?;
        let item = fields(
            p,
            &[
                ("resolve", settlement(p, a[0])?),
                ("reject", settlement(p, a[1])?),
            ],
        )?;
        put(pending, id, item)?;
        let signal = p.get(c"signal")?;
        if !signal.nullish()? {
            call(
                signal,
                c"addEventListener",
                &[text(p, "abort")?, abort, once(p)?],
            )?;
        }
        if let Err(error) = send(client, p.get(c"message")?) {
            reject_item(p, caught_value(p, error)?)?;
        }
        undef(p)
    })
}

fn settlement<'a>(p: L<'a>, function_value: L<'a>) -> Result<L<'a>> {
    let ctx = fields(p, &[("request", p), ("function", function_value)])?;
    function(ctx, "", 1, 1, |p, a| {
        let request = p.get(c"request")?;
        clear_timer(p, request.get(c"timer")?)?;
        let signal = request.get(c"signal")?;
        if !signal.nullish()? {
            call(
                signal,
                c"removeEventListener",
                &[text(p, "abort")?, request.get(c"abort")?],
            )?;
        }
        delete(
            request.get(c"client")?.get(c"pending")?,
            request.get(c"id")?,
        )?;
        p.get(c"function")?.call_plain(a)
    })
}

fn reject_item<'a>(p: L<'a>, error: L<'a>) -> Result<()> {
    let id = p.get(c"id")?;
    let item = get(p.get(c"client")?.get(c"pending")?, id)?;
    if !item.nullish()? {
        call(item, c"reject", &[error])?;
    }
    Ok(())
}

fn cancel<'a>(p: L<'a>, reason: &str) -> Result<L<'a>> {
    let params = fields(
        p,
        &[("requestId", p.get(c"id")?), ("reason", text(p, reason)?)],
    )?;
    let notice = fields(
        p,
        &[
            ("method", text(p, "notifications/cancelled")?),
            ("params", params),
        ],
    )?;
    p.catch(|| send(p.get(c"client")?, notice))?;
    reject_item(p, error_value(p, reason)?)?;
    undef(p)
}

fn initialize<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let client = fields(
            p,
            &[
                ("name", text(p, "multicc-pi")?),
                ("version", text(p, "1.0.0")?),
            ],
        )?;
        let params = fields(
            p,
            &[
                ("protocolVersion", text(p, "2025-06-18")?),
                ("capabilities", obj(p)?),
                ("clientInfo", client),
            ],
        )?;
        let options = fields(p, &[("timeout", num(p, 10000.)?)])?;
        let hello = request(p, &mut [text(p, "initialize")?, params, options])?;
        then(hello, p, |p, _| {
            send(
                p,
                fields(p, &[("method", text(p, "notifications/initialized")?)])?,
            )?;
            request(
                p,
                &mut [
                    text(p, "tools/list")?,
                    obj(p)?,
                    fields(p, &[("timeout", num(p, 10000.)?)])?,
                ],
            )
        })
    })
}

fn close<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if p.get(c"disposed")?.truthy()? {
        return undef(p);
    }
    p.set(c"disposed", flag(p, true)?)?;
    finish_all(p, error_value(p, "MultiCC router closed")?)?;
    call(p.get(c"lines")?, c"close", &[])?;
    let child = p.get(c"child")?;
    call(child.get(c"stdin")?, c"destroy", &[])?;
    call(child, c"kill", &[])?;
    if child.get(c"exitCode")?.kind()? == sys::ValueType::napi_null
        && child.get(c"signalCode")?.kind()? == sys::ValueType::napi_null
    {
        let kill = function(child, "", 0, 0, |child, _| {
            call(child, c"kill", &[text(child, "SIGKILL")?])
        })?;
        let timer = p
            .global()?
            .get(c"setTimeout")?
            .call_plain(&[kill, p.get(c"grace")?])?;
        p.set(c"killTimer", timer)?;
        call(timer, c"unref", &[])?;
    }
    undef(p)
}
