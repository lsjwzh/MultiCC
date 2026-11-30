//! HTTP authentication composition. Rust owns validation, route ordering,
//! relay Promise continuations and gateway response capture. Express and live
//! credential/store callbacks remain injected transport ports.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn native(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"getNative")?.call_plain(&[])
}
fn entry(p: L<'_>) -> Result<L<'_>> {
    p.get(c"entry")
}
fn require_function(value: L<'_>, name: &str) -> Result<()> {
    if !callable(value)? {
        return Err(value.type_error(&format!("[auth] {name} must be a function")));
    }
    Ok(())
}
fn invoke_gate<'a>(p: L<'a>, stage: &str, port: L<'a>) -> Result<L<'a>> {
    call(
        p.get(c"native")?,
        c"httpEntryGate",
        &[
            text(p, stage)?,
            p.get(c"req")?,
            p.get(c"res")?,
            p.get(c"next")?,
            port,
        ],
    )
}
fn resume<'a>(p: L<'a>, value: L<'a>, failed: bool) -> Result<L<'a>> {
    if p.get(c"res")?.get(c"destroyed")?.truthy()? {
        return undef(p);
    }
    let resolver = function(value, "relayResult", 0, 0, move |value, _| {
        if failed {
            napi::check_status!(unsafe { sys::napi_throw(value.env(), value.raw()) })?;
            return Err(napi::Error::new(
                napi::Status::PendingException,
                "relay authorization failed",
            ));
        }
        Ok(value)
    })?;
    invoke_gate(
        p,
        "auth-resume",
        copy(entry(p)?, &[("authorizeProviderRelayRequest", resolver)])?,
    )
}
fn gate<'a>(p: L<'a>, stage: &str) -> Result<L<'a>> {
    let p = copy(p, &[("native", native(p)?)])?;
    if stage != "auth" || !p.get(c"asyncRelay")?.truthy()? {
        return invoke_gate(p, stage, entry(p)?);
    }
    let deferred = obj(p)?;
    let p = copy(p, &[("deferred", deferred)])?;
    let capture = function(p, "deferProviderRelay", 1, 1, |p, a| {
        p.set(c"input", a[0])?;
        p.get(c"deferred")
    })?;
    let prepared = invoke_gate(
        p,
        "auth-prepare",
        copy(entry(p)?, &[("deferProviderRelay", capture)])?,
    )?;
    if !prepared.equals(deferred)? {
        return Ok(prepared);
    }
    let pending = then(undef(p)?, p, |p, _| {
        p.get(c"asyncRelay")?.call_plain(&[p.get(c"input")?])
    })?;
    let pending = call(
        pending,
        c"then",
        &[
            function(p, "authorized", 1, 1, |p, a| resume(p, a[0], false))?,
            function(p, "authorizationFailed", 1, 1, |p, a| resume(p, a[0], true))?,
        ],
    )?;
    call(pending, c"catch", &[p.get(c"next")?])
}
fn gate_handler<'a>(p: L<'a>, stage: &'static str) -> Result<L<'a>> {
    function(p, "", 3, 3, move |p, a| {
        gate(
            copy(p, &[("req", a[0]), ("res", a[1]), ("next", a[2])])?,
            stage,
        )
    })
}
fn route<'a>(p: L<'a>, stage: &'static str) -> Result<L<'a>> {
    function(p, "", 2, 2, move |p, a| {
        call(
            native(p)?,
            c"httpAuthRoute",
            &[text(p, stage)?, a[0], a[1], entry(p)?],
        )
    })
}
fn gateway_child(p: L<'_>) -> Result<bool> {
    root(p)?.get(c"isGatewayChild")?.call_plain(&[])?.truthy()
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    call(
        app,
        c"use",
        &[text(p, "/api")?, gate_handler(p, "shutdown")?],
    )?;
    call(app, c"use", &[gate_handler(p, "peer")?])?;
    if !gateway_child(p)? {
        call(app, c"get", &[text(p, "/login")?, route(p, "login-page")?])?;
        call(
            app,
            c"post",
            &[
                text(p, "/login")?,
                call(
                    p.get(c"express")?,
                    c"urlencoded",
                    &[fields(p, &[("extended", flag(p, false)?)])?],
                )?,
                route(p, "login")?,
            ],
        )?;
        call(app, c"get", &[text(p, "/logout")?, route(p, "logout")?])?;
    }
    call(app, c"use", &[gate_handler(p, "auth")?])?;
    if !gateway_child(p)? {
        call(
            app,
            c"post",
            &[text(p, "/api/auth/exchange")?, route(p, "exchange")?],
        )?;
        call(
            app,
            c"post",
            &[
                text(p, "/api/auth/ws-ticket")?,
                call(
                    p.get(c"express")?,
                    c"json",
                    &[fields(p, &[("limit", text(p, "4kb")?)])?],
                )?,
                route(p, "ws-ticket")?,
            ],
        )?;
    }
    undef(p)
}
fn captured<'a>(p: L<'a>, body: L<'a>, redirect: bool) -> Result<L<'a>> {
    let out = fields(
        p,
        &[
            ("allowed", flag(p, false)?),
            (
                "status",
                if redirect {
                    num(p, 302.0)?
                } else {
                    p.get(c"status")?
                },
            ),
            (if redirect { "location" } else { "body" }, body),
            ("headers", p.get(c"headers")?),
        ],
    )?;
    p.get(c"resolve")?.call_plain(&[out])?;
    p.get(c"res")
}
fn admit<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = copy(p, &[("req", a[0])])?;
    let executor = function(p, "", 2, 2, |p, a| {
        let p = copy(
            p,
            &[
                ("resolve", a[0]),
                ("reject", a[1]),
                ("headers", obj(p)?),
                ("status", num(p, 200.0)?),
            ],
        )?;
        let res = methods(
            p,
            &[
                ("status", 1, |p, a| {
                    p.set(c"status", a[0])?;
                    p.get(c"res")
                }),
                ("setHeader", 2, |p, a| {
                    let value = string(a[1])?;
                    p.get(c"headers")?.set_key(a[0], value)?;
                    p.get(c"res")
                }),
                ("json", 1, |p, a| captured(p, a[0], false)),
                ("redirect", 1, |p, a| captured(p, a[0], true)),
            ],
        )?;
        res.set(c"destroyed", flag(p, false)?)?;
        p.set(c"res", res)?;
        let admitted = function(p, "admitted", 1, 1, |p, a| {
            if a[0].truthy()? {
                return p.get(c"reject")?.call_plain(&[a[0]]);
            }
            p.get(c"resolve")?.call_plain(&[fields(
                p,
                &[("allowed", flag(p, true)?), ("headers", p.get(c"headers")?)],
            )?])
        })?;
        let p = copy(p, &[("admitted", admitted)])?;
        let authenticate = function(p, "authenticate", 1, 1, |p, a| {
            if a[0].truthy()? {
                return p.get(c"reject")?.call_plain(&[a[0]]);
            }
            gate(copy(p, &[("next", p.get(c"admitted")?)])?, "auth")
        })?;
        let p = copy(p, &[("next", authenticate)])?;
        let pending = then(undef(p)?, p, |p, _| gate(p, "peer"))?;
        call(pending, c"catch", &[p.get(c"reject")?])?;
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let raw = or(a[0], obj(ports)?)?;
    let d = obj(ports)?;
    // Read all destructured dependencies before validation, once and in order.
    for key in [
        c"express",
        c"authSecurity",
        c"isLocalRequest",
        c"parseCookies",
        c"normalizeRedirect",
        c"escapeHtmlAttribute",
        c"metrics",
        c"logger",
        c"createErrorDto",
        c"getAccessToken",
        c"getShuttingDown",
        c"authorizeProviderRelayRequest",
        c"authorizeProviderRelayRequestAsync",
        c"isRequestPeerAllowed",
        c"authorizeScopedRequest",
        c"allowLegacyTokenQuery",
    ] {
        let mut value = raw.get(key)?;
        if value.undefined()? {
            value = match key.to_bytes() {
                b"authorizeProviderRelayRequest" => {
                    function(ports, "authorizeProviderRelayRequest", 0, 0, |p, _| null(p))?
                }
                b"isRequestPeerAllowed" => {
                    function(ports, "isRequestPeerAllowed", 0, 0, |p, _| flag(p, true))?
                }
                b"authorizeScopedRequest" => {
                    function(ports, "authorizeScopedRequest", 0, 0, |p, _| flag(p, false))?
                }
                b"allowLegacyTokenQuery" => flag(ports, false)?,
                _ => value,
            };
        }
        d.set(key, value)?;
    }
    let express = d.get(c"express")?;
    if !express.truthy()?
        || !callable(express.get(c"urlencoded")?)?
        || !callable(express.get(c"json")?)?
    {
        return Err(d.type_error("[auth] express (with urlencoded/json) is required"));
    }
    let security = d.get(c"authSecurity")?;
    let mut valid = security.truthy()?;
    for key in [
        c"createCookie",
        c"verifyCookie",
        c"verifyAccessToken",
        c"issueWsTicket",
    ] {
        if valid {
            valid = callable(security.get(key)?)?;
        }
    }
    if !valid {
        return Err(d.type_error(
            "[auth] authSecurity must expose cookie, access-token and WebSocket-ticket methods",
        ));
    }
    for key in [
        c"isLocalRequest",
        c"parseCookies",
        c"normalizeRedirect",
        c"escapeHtmlAttribute",
        c"createErrorDto",
        c"getAccessToken",
        c"getShuttingDown",
        c"authorizeProviderRelayRequest",
        c"isRequestPeerAllowed",
        c"authorizeScopedRequest",
    ] {
        require_function(d.get(key)?, key.to_str().unwrap())?;
    }
    for (key, method, message) in [
        (c"metrics", c"inc", "[auth] metrics.inc is required"),
        (c"logger", c"warn", "[auth] logger.warn is required"),
    ] {
        let value = d.get(key)?;
        if !value.truthy()? || !callable(value.get(method)?)? {
            return Err(d.type_error(message));
        }
    }
    let port = obj(d)?;
    for key in [
        c"authSecurity",
        c"isLocalRequest",
        c"parseCookies",
        c"metrics",
        c"logger",
        c"createErrorDto",
        c"getAccessToken",
        c"getShuttingDown",
        c"authorizeProviderRelayRequest",
        c"isRequestPeerAllowed",
        c"authorizeScopedRequest",
        c"allowLegacyTokenQuery",
        c"normalizeRedirect",
        c"escapeHtmlAttribute",
    ] {
        port.set(key, d.get(key)?)?;
    }
    call(port.global()?.get(c"Object")?, c"freeze", &[port])?;
    let async_relay = d.get(c"authorizeProviderRelayRequestAsync")?;
    if !async_relay.undefined()? {
        require_function(async_relay, "authorizeProviderRelayRequestAsync")?;
    }
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("entry", port),
            ("express", express),
            ("asyncRelay", async_relay),
        ],
    )?;
    methods(
        p,
        &[
            ("mountRoutes", 1, mount),
            ("isAuthenticated", 1, |p, a| {
                call(native(p)?, c"httpEntryAuthenticated", &[a[0], entry(p)?])
            }),
            ("authCookieHeader", 2, |p, a| {
                call(native(p)?, c"httpEntryCookie", &[a[0], entry(p)?, a[1]])
            }),
            ("admitGatewayRequest", 1, admit),
        ],
    )
}
#[napi]
pub fn auth_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(L::new(&env, ports), &[("createAuthRuntime", 1, create)])?.raw())
}
