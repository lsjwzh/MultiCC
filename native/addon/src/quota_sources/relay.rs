use super::*;
fn state(p: L<'_>) -> Result<String> {
    strv(p.get(c"state")?)
}
fn set_state<'a>(p: L<'a>, v: &str) -> Result<()> {
    p.set(c"state", text(p, v)?)
}
fn emit<'a>(p: L<'a>, name: &str, args: &[L<'a>]) -> Result<L<'a>> {
    let mut a = vec![text(p, name)?];
    a.extend_from_slice(args);
    call(p.get(c"socket")?, c"emit", &a)
}
fn gateway_error(v: L<'_>) -> Result<L<'_>> {
    let e = error_value(
        v,
        &format!(
            "{}{}",
            strv(v.get(c"error")?)?,
            if v.get(c"detail")?.truthy()? {
                format!(": {}", strv(v.get(c"detail")?)?)
            } else {
                String::new()
            }
        ),
    )?;
    e.set(c"code", v.get(c"error")?)?;
    let retry = v.get(c"retryAfterMs")?;
    if !retry.undefined()? {
        e.set(c"retryAfterMs", retry)?;
    }
    Ok(e)
}
fn fail<'a>(p: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let st = state(p)?;
    if st == "open" || st == "closed" {
        return undef(p);
    }
    set_state(p, "closed")?;
    clear_timer(p, c"pendingTimer")?;
    if !p.get(c"closedByUser")?.truthy()? {
        emit(p, "error", &[e])?;
    }
    undef(p)
}
fn direct<'a>(p: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    if p.get(c"closedByUser")?.truthy()? || p.get(c"direct")?.truthy()? {
        return undef(p);
    }
    set_state(p, "direct")?;
    p.set(c"relay", null(p)?)?;
    let socket = p.get(c"socket")?;
    socket.set(c"transport", text(p, "direct")?)?;
    socket.set(c"fallbackReason", reason)?;
    let ws = match p.get(c"WebSocketImpl")?.construct(&[
        p.get(c"url")?,
        fields(
            p,
            &[
                ("perMessageDeflate", flag(p, false)?),
                ("maxPayload", num(p, 268435456.)?),
            ],
        )?,
    ]) {
        Ok(v) => v,
        Err(e) => return fail(p, caught_value(p, e)?),
    };
    p.set(c"direct", ws)?;
    on(ws, "open", p, |p, _| {
        set_state(p, "open")?;
        emit(p, "open", &[])
    })?;
    on(ws, "message", p, |p, a| {
        let buffer = ports(p)?.get(c"Buffer")?;
        let value = if call(buffer, c"isBuffer", &[a[0]])?.truthy()? {
            a[0]
        } else {
            call(buffer, c"from", &[string(a[0])?])?
        };
        emit(p, "message", &[value])
    })?;
    on(ws, "error", p, |p, a| {
        if state(p)? == "open" {
            emit(p, "error", &[a[0]])
        } else {
            fail(p, a[0])
        }
    })?;
    on(ws, "close", p, |p, _| {
        if state(p)? == "open" {
            set_state(p, "closed")?;
            if !p.get(c"closedByUser")?.truthy()? {
                emit(p, "close", &[])?;
            }
            undef(p)
        } else {
            fail(p, error_value(p, "CDP socket closed before it opened")?)
        }
    })?;
    undef(p)
}
fn unreachable<'a>(attempt: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let p = attempt.get(c"owner")?;
    if attempt.get(c"over")?.truthy()? || state(p)? != "connecting" {
        return undef(p);
    }
    attempt.set(c"over", flag(p, true)?)?;
    clear_timer(attempt, c"timer")?;
    let c = attempt.get(c"connection")?;
    if c.truthy()? {
        ignore(p, c, c"destroy", &[])?;
    }
    let code = e.optional(c"code")?;
    let missing = code.is_string("ENOENT")? || code.is_string("ECONNREFUSED")?;
    let provisioner = p.get(c"provisioner")?;
    if missing
        && !p.get(c"autostarted")?.truthy()?
        && !call(
            ports(p)?.get(c"cdpd")?,
            c"autostartDisabled",
            &[p.get(c"env")?],
        )?
        .truthy()?
        && provisioner.truthy()?
    {
        p.set(c"autostarted", flag(p, true)?)?;
        let job = then(call(provisioner, c"ensure", &[])?, p, |p, a| {
            if p.get(c"closedByUser")?.truthy()? || state(p)? != "connecting" {
                return undef(p);
            }
            let result = a[0];
            let action = result.optional(c"action")?;
            if result.truthy()?
                && (action.is_string("started")? || action.is_string("already-running")?)
            {
                via_gateway(p)
            } else {
                direct(
                    p,
                    cat(
                        p,
                        &[
                            text(p, "gateway ")?,
                            if result.truthy()? {
                                or(result.get(c"reason")?, action)?
                            } else {
                                text(p, "unavailable")?
                            },
                        ],
                    )?,
                )
            }
        })?;
        return recover(job, p, |p, a| {
            direct(
                p,
                cat(
                    p,
                    &[text(p, "gateway start failed: ")?, a[0].get(c"message")?],
                )?,
            )
        });
    }
    direct(
        p,
        if e.truthy()? {
            e.get(c"message")?
        } else {
            text(p, "gateway unavailable")?
        },
    )
}
fn control<'a>(attempt: L<'a>, m: L<'a>) -> Result<L<'a>> {
    let p = attempt.get(c"owner")?;
    let st = state(p)?;
    let c = attempt.get(c"connection")?;
    if m.get(c"ok")?.is_true()? && m.get(c"phase")?.is_string("accepted")? {
        if st != "connecting" {
            return undef(p);
        }
        set_state(p, "accepted")?;
        attempt.set(c"over", flag(p, true)?)?;
        clear_timer(attempt, c"timer")?;
        p.get(c"socket")?.set(c"transport", text(p, "gateway")?)?;
        timer(
            p,
            c"pendingTimer",
            p.get(c"pendingAfterMs")?,
            |p, _| {
                p.set(c"pendingTimer", null(p)?)?;
                emit(p, "pending", &[])
            },
            true,
        )?;
        return undef(p);
    }
    if m.get(c"ok")?.is_true()? && m.get(c"phase")?.is_string("ready")? {
        if st != "accepted" {
            return undef(p);
        }
        clear_timer(p, c"pendingTimer")?;
        set_state(p, "open")?;
        p.get(c"socket")?.set(c"mode", m.get(c"mode")?)?;
        return emit(p, "open", &[]);
    }
    if m.get(c"ok")?.is_true()? {
        if st == "connecting" {
            attempt.set(c"over", flag(p, true)?)?;
            clear_timer(attempt, c"timer")?;
            call(c, c"destroy", &[])?;
            direct(p, text(p, "incompatible gateway")?)?;
        }
        return undef(p);
    }
    p.get(c"socket")?.set(c"closeReason", m)?;
    if st == "connecting" && m.get(c"error")?.is_string("bad-request")? {
        attempt.set(c"over", flag(p, true)?)?;
        clear_timer(attempt, c"timer")?;
        call(c, c"destroy", &[])?;
        return direct(p, m.get(c"error")?);
    }
    if st == "connecting" || st == "accepted" {
        attempt.set(c"over", flag(p, true)?)?;
        clear_timer(attempt, c"timer")?;
        call(c, c"destroy", &[])?;
        return fail(p, gateway_error(m)?);
    }
    undef(p)
}
fn line_reader<'a>(p: L<'a>, on_line: L<'a>) -> Result<L<'a>> {
    function(
        fields(p, &[("buffer", text(p, "")?), ("onLine", on_line)])?,
        "readLine",
        1,
        1,
        |p, a| {
            p.set(c"buffer", cat(p, &[p.get(c"buffer")?, a[0]])?)?;
            loop {
                let b = p.get(c"buffer")?;
                let nl = call(b, c"indexOf", &[text(p, "\n")?])?.number()?;
                if nl < 0. {
                    break;
                }
                let line = slice(b, 0., Some(nl))?;
                p.set(c"buffer", slice(b, nl + 1., None)?)?;
                if trim(line)?.truthy()? {
                    call(p, c"onLine", &[line])?;
                }
            }
            undef(p)
        },
    )
}
fn via_gateway(p: L<'_>) -> Result<L<'_>> {
    let attempt = ctx(p, &[("owner", p)])?;
    let c = match call(
        p.get(c"netModule")?,
        c"createConnection",
        &[fields(
            p,
            &[(
                "path",
                call(ports(p)?.get(c"cdpd")?, c"socketPath", &[p.get(c"env")?])?,
            )],
        )?],
    ) {
        Ok(c) => c,
        Err(e) => return unreachable(attempt, caught_value(p, e)?),
    };
    attempt.set(c"connection", c)?;
    p.set(c"relay", c)?;
    timer(
        attempt,
        c"timer",
        p.get(c"acceptTimeoutMs")?,
        |p, _| unreachable(p, error_value(p, "the CDP gateway did not answer")?),
        true,
    )?;
    let on_line = function(attempt, "relayLine", 1, 1, |a, args| {
        let p = a.get(c"owner")?;
        let line = args[0];
        if strv(line)?.starts_with("{\"ok\"") {
            if let Some(m) = a.catch(|| parse(line))? {
                if m.get(c"id")?.undefined()? && m.get(c"method")?.undefined()? {
                    return control(a, m);
                }
            }
        }
        if state(p)? == "open" {
            let b = call(ports(p)?.get(c"Buffer")?, c"from", &[line])?;
            emit(p, "message", &[b])?;
        }
        undef(p)
    })?;
    attempt.set(c"reader", line_reader(attempt, on_line)?)?;
    on(c, "connect", attempt, |a, _| {
        let p = a.get(c"owner")?;
        let hello = fields(p, &[("op", text(p, "cdp")?), ("wsUrl", p.get(c"url")?)])?;
        if p.get(c"lane")?.truthy()? {
            hello.set(c"lane", p.get(c"lane")?)?;
        }
        call(
            a.get(c"connection")?,
            c"write",
            &[cat(p, &[stringify(hello)?, text(p, "\n")?])?],
        )
    })?;
    on(c, "data", attempt, |a, args| {
        call(
            a,
            c"reader",
            &[call(args[0], c"toString", &[text(a, "utf8")?])?],
        )
    })?;
    on(c, "error", attempt, |a, args| unreachable(a, args[0]))?;
    on(c, "close", attempt, |a, _| {
        let p = a.get(c"owner")?;
        if p.get(c"relay")?.equals(a.get(c"connection")?)? {
            p.set(c"relay", null(p)?)?;
        }
        match state(p)?.as_str() {
            "connecting" => {
                unreachable(a, error_value(p, "the CDP gateway closed the connection")?)
            }
            "accepted" => fail(
                p,
                gateway_error(or(
                    p.get(c"socket")?.get(c"closeReason")?,
                    fields(p, &[("error", text(p, "cdp-gateway-closed")?)])?,
                )?)?,
            ),
            "open" => {
                set_state(p, "closed")?;
                if !p.get(c"closedByUser")?.truthy()? {
                    emit(p, "close", &[])?;
                }
                undef(p)
            }
            _ => undef(p),
        }
    })?;
    undef(p)
}
fn provisioner<'a>(api: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let cdpd = ports(api)?.get(c"cdpd")?;
    if e.equals(env(api)?)? {
        return call(cdpd, c"sharedCdpdProvisioner", &[]);
    }
    let cache = api.get(c"provisioners")?;
    if !has(cache, e)? {
        put(
            cache,
            e,
            call(
                cdpd,
                c"createCdpdProvisioner",
                &[fields(api, &[("env", e)])?],
            )?,
        )?;
    }
    get(cache, e)
}
fn preflight<'a>(api: L<'a>, pr: L<'a>, e: L<'a>) -> Result<L<'a>> {
    if !pr.truthy()? || call(ports(api)?.get(c"cdpd")?, c"autostartDisabled", &[e])?.truthy()? {
        return resolved(null(api)?);
    }
    let cache = api.get(c"preflights")?;
    if has(cache, pr)? {
        return get(cache, pr);
    }
    let p = ctx(api, &[("cache", cache), ("provisioner", pr)])?;
    let job = recover(
        then(undef(api)?, p, |p, _| {
            call(p.get(c"provisioner")?, c"ensure", &[])
        })?,
        p,
        |p, _| null(p),
    )?;
    put(cache, pr, job)?;
    then(job, p, |p, _| {
        timer(
            p,
            c"expiry",
            num(p, 60000.)?,
            |p, _| {
                delete(p.get(c"cache")?, p.get(c"provisioner")?)?;
                undef(p)
            },
            true,
        )?;
        undef(p)
    })?;
    Ok(job)
}
fn open<'a>(api: L<'a>, url: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let o = default_object(options)?;
    let e = with_default(o.get(c"env")?, env(api)?)?;
    let pr = if o.get(c"provisioner")?.undefined()? {
        provisioner(api, e)?
    } else {
        o.get(c"provisioner")?
    };
    let socket = ports(api)?.get(c"EventEmitter")?.construct(&[])?;
    socket.set(c"transport", null(api)?)?;
    socket.set(c"closeReason", null(api)?)?;
    let p = ctx(
        api,
        &[
            ("env", e),
            ("url", url),
            ("socket", socket),
            ("provisioner", pr),
            ("state", text(api, "connecting")?),
            ("lane", with_default(o.get(c"lane")?, null(api)?)?),
            (
                "WebSocketImpl",
                with_default(o.get(c"WebSocketImpl")?, ports(api)?.get(c"WebSocket")?)?,
            ),
            (
                "netModule",
                with_default(o.get(c"netModule")?, ports(api)?.get(c"net")?)?,
            ),
            (
                "acceptTimeoutMs",
                with_default(o.get(c"acceptTimeoutMs")?, num(api, 1500.)?)?,
            ),
            (
                "pendingAfterMs",
                with_default(o.get(c"pendingAfterMs")?, num(api, 1000.)?)?,
            ),
        ],
    )?;
    socket.set(
        c"send",
        function(p, "send", 1, 1, |p, a| {
            if p.get(c"closedByUser")?.truthy()? {
                return undef(p);
            }
            let direct = p.get(c"direct")?;
            if direct.truthy()? {
                call(direct, c"send", &[a[0]])?;
                return undef(p);
            }
            let relay = p.get(c"relay")?;
            if !relay.truthy()? {
                return Err(error_value(p, "CDP socket is not open")?.throw_error());
            }
            call(relay, c"write", &[cat(p, &[a[0], text(p, "\n")?])?])?;
            undef(p)
        })?,
    )?;
    socket.set(
        c"close",
        function(p, "close", 0, 0, |p, _| {
            if p.get(c"closedByUser")?.truthy()? {
                return undef(p);
            }
            p.set(c"closedByUser", flag(p, true)?)?;
            clear_timer(p, c"pendingTimer")?;
            let relay = p.get(c"relay")?;
            if relay.truthy()? {
                ignore(p, relay, c"destroy", &[])?;
                p.set(c"relay", null(p)?)?;
            }
            let direct = p.get(c"direct")?;
            if direct.truthy()? {
                ignore(p, direct, c"close", &[])?;
            }
            undef(p)
        })?,
    )?;
    if call(ports(api)?.get(c"cdpd")?, c"gatewayDisabled", &[e])?.truthy()? {
        direct(p, text(p, "disabled")?)?;
    } else {
        then(preflight(api, pr, e)?, p, |p, a| {
            if p.get(c"closedByUser")?.truthy()? || state(p)? != "connecting" {
                return undef(p);
            }
            if a[0]
                .optional(c"reason")?
                .is_string("incompatible-running")?
            {
                direct(p, text(p, "incompatible gateway")?)
            } else {
                via_gateway(p)
            }
        })?;
    }
    Ok(socket)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let p = ctx(
        p,
        &[
            ("preflights", p.global()?.get(c"WeakMap")?.construct(&[])?),
            ("provisioners", p.global()?.get(c"WeakMap")?.construct(&[])?),
        ],
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("openCdpSocket", 1, 2, |p, a| open(p, a[0], a[1])),
            ("createLineReader", 1, 1, |p, a| line_reader(p, a[0])),
        ],
    )?;
    let codes = set(p)?;
    call(codes, c"add", &[text(p, "bad-request")?])?;
    api.set(c"DIRECT_FALLBACK_CODES", codes)?;
    Ok(api)
}
