//! Express and Node streams stay live host objects; Rust owns proxy lifecycle,
//! body replay, failure handling and the single upgrade dispatcher.
use crate::event_push_ports::util::*;
use napi_derive::napi;
const PREFIX: &str = "/voice-gateway/web";
fn native<'a>(p: L<'a>, name: &std::ffi::CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"ports")?.get(c"addon")?, name, args)
}
fn on<'a>(v: L<'a>, event: &str, cb: L<'a>) -> Result<()> {
    call(v, c"on", &[text(v, event)?, cb])?;
    Ok(())
}
fn destroy_on_error<'a>(source: L<'a>, target: L<'a>) -> Result<()> {
    on(
        source,
        "error",
        function(target, "", 0, 0, |t, _| call(t, c"destroy", &[]))?,
    )
}
fn failure<'a>(res: L<'a>, code: f64, message: &str) -> Result<L<'a>> {
    call(
        call(res, c"status", &[num(res, code)?])?,
        c"json",
        &[fields(
            res,
            &[("ok", flag(res, false)?), ("error", text(res, message)?)],
        )?],
    )?;
    undef(res)
}
fn request_options<'a>(target: L<'a>, path: L<'a>, method: L<'a>, headers: L<'a>) -> Result<L<'a>> {
    fields(
        target,
        &[
            ("hostname", target.get(c"hostname")?),
            ("port", target.get(c"port")?),
            ("path", path),
            ("method", method),
            ("headers", headers),
        ],
    )
}
fn http<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let target = native(p, c"voiceProxyTarget", &[p.get(c"runtime")?])?;
    if !target.truthy()? {
        return failure(res, 503., "voice_gateway_not_running");
    }
    let headers = native(p, c"voiceProxyHeaders", &[req, target])?;
    // Express middleware may expose body through an accessor. Preserve the
    // separate null check, typeof check and serialization reads.
    let has_object_body = if req.get(c"body")?.nullish()? {
        false
    } else {
        let value = req.get(c"body")?;
        object(value)? || value.kind()? == sys::ValueType::napi_null
    };
    let body = if has_object_body {
        let body = stringify(req.get(c"body")?)?;
        headers.set(c"content-type", text(p, "application/json")?)?;
        headers.set(
            c"content-length",
            call(p.get(c"ports")?.get(c"Buffer")?, c"byteLength", &[body])?,
        )?;
        body
    } else {
        null(p)?
    };
    let response = function(res, "", 1, 1, |res, a| {
        call(
            res,
            c"writeHead",
            &[
                or(a[0].get(c"statusCode")?, num(res, 502.)?)?,
                a[0].get(c"headers")?,
            ],
        )?;
        call(a[0], c"pipe", &[res])?;
        undef(res)
    })?;
    let proxy = call(
        p.get(c"ports")?.get(c"http")?,
        c"request",
        &[
            request_options(target, req.get(c"url")?, req.get(c"method")?, headers)?,
            response,
        ],
    )?;
    let state = fields(p, &[("res", res), ("log", p.get(c"log")?)])?;
    on(
        proxy,
        "error",
        function(state, "", 1, 1, |p, a| {
            let logger = p.get(c"log")?;
            let warn = logger.get(c"warn")?;
            if !warn.nullish()? {
                warn.call(
                    logger,
                    &[
                        text(p, "[multicc/voice] web proxy error")?,
                        fields(p, &[("error", a[0].optional(c"message")?)])?,
                    ],
                )?;
            }
            let res = p.get(c"res")?;
            if !res.get(c"headersSent")?.truthy()? {
                failure(res, 502., "voice_proxy_unreachable")?;
            } else {
                call(res, c"end", &[])?;
            }
            undef(p)
        })?,
    )?;
    if !body.nullish()? {
        call(proxy, c"end", &[body])?;
    } else {
        call(req, c"pipe", &[proxy])?;
    }
    undef(p)
}
fn upgrade<'a>(p: L<'a>, req: L<'a>, socket: L<'a>, head: L<'a>) -> Result<L<'a>> {
    let target = native(p, c"voiceProxyTarget", &[p.get(c"runtime")?])?;
    if !target.truthy()? {
        call(socket, c"destroy", &[])?;
        return undef(p);
    }
    let path = native(p, c"voiceProxyPath", &[req.get(c"url")?])?;
    let headers = native(p, c"voiceProxyHeaders", &[req, target])?;
    let proxy = call(
        p.get(c"ports")?.get(c"http")?,
        c"request",
        &[request_options(target, path, text(p, "GET")?, headers)?],
    )?;
    let state = fields(
        p,
        &[
            ("ports", p.get(c"ports")?),
            ("socket", socket),
            ("head", head),
        ],
    )?;
    on(
        proxy,
        "upgrade",
        function(state, "", 3, 3, |p, a| {
            let socket = p.get(c"socket")?;
            call(
                socket,
                c"write",
                &[native(p, c"voiceUpgradeHead", &[a[0], flag(p, false)?])?],
            )?;
            if a[2].truthy()? && a[2].get(c"length")?.truthy()? {
                call(a[1], c"unshift", &[a[2]])?;
            }
            let head = p.get(c"head")?;
            if head.truthy()? && head.get(c"length")?.truthy()? {
                call(socket, c"unshift", &[head])?;
            }
            destroy_on_error(a[1], socket)?;
            destroy_on_error(socket, a[1])?;
            call(a[1], c"pipe", &[socket])?;
            call(socket, c"pipe", &[a[1]])?;
            undef(p)
        })?,
    )?;
    on(
        proxy,
        "response",
        function(state, "", 1, 1, |p, a| {
            let socket = p.get(c"socket")?;
            call(
                socket,
                c"write",
                &[native(p, c"voiceUpgradeHead", &[a[0], flag(p, true)?])?],
            )?;
            call(a[0], c"pipe", &[socket])?;
            on(
                a[0],
                "end",
                function(socket, "", 0, 0, |s, _| call(s, c"end", &[]))?,
            )?;
            undef(p)
        })?,
    )?;
    destroy_on_error(proxy, socket)?;
    destroy_on_error(socket, proxy)?;
    call(proxy, c"end", &[])?;
    undef(p)
}
#[napi]
pub fn voice_proxy_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createVoiceGatewayWebProxy", 0, 1, |ports, a| {
                let opts = default_object(a[0])?;
                let runtime = opts.get(c"runtime")?;
                let log = opts.get(c"log")?;
                let log = if log.undefined()? {
                    ports.global()?.get(c"console")?
                } else {
                    log
                };
                if !runtime.truthy()? || !callable(runtime.get(c"statusGlobal")?)? {
                    return Err(
                        ports.type_error("voice web proxy requires the qwen audio supervisor")
                    );
                }
                let p = fields(
                    ports,
                    &[("ports", ports), ("runtime", runtime), ("log", log)],
                )?;
                let api = fields(p, &[("PREFIX", text(p, PREFIX)?)])?;
                api.spread_from(methods(
                    p,
                    &[
                        ("mountRoutes", 1, |p, a| {
                            call(
                                a[0],
                                c"use",
                                &[
                                    text(p, PREFIX)?,
                                    function(p, "", 2, 2, |p, a| http(p, a[0], a[1]))?,
                                ],
                            )?;
                            undef(p)
                        }),
                        ("handleUpgrade", 3, |p, a| upgrade(p, a[0], a[1], a[2])),
                    ],
                )?)?;
                api.freeze()
            }),
            ("wireUpgrade", 3, 3, |p, a| {
                if !a[0].truthy()? || !callable(a[0].get(c"on")?)? {
                    return undef(p);
                }
                let state = fields(p, &[("wss", a[1]), ("webProxy", a[2])])?;
                on(
                    a[0],
                    "upgrade",
                    function(state, "", 3, 3, |p, a| {
                        let web = p.get(c"webProxy")?;
                        if web.truthy()?
                            && call(
                                or(a[0].get(c"url")?, text(p, "")?)?,
                                c"startsWith",
                                &[web.get(c"PREFIX")?],
                            )?
                            .truthy()?
                        {
                            call(web, c"handleUpgrade", a)?;
                            return undef(p);
                        }
                        let wss = p.get(c"wss")?;
                        if wss.truthy()? && callable(wss.get(c"handleUpgrade")?)? {
                            let cb = function(wss, "", 2, 2, |wss, a| {
                                call(wss, c"emit", &[text(wss, "connection")?, a[0], a[1]])
                            })?;
                            call(wss, c"handleUpgrade", &[a[0], a[1], a[2], cb])?;
                        }
                        undef(p)
                    })?,
                )?;
                undef(p)
            }),
        ],
    )?;
    api.set(c"PROXY_PREFIX", text(p, PREFIX)?)?;
    Ok(api.raw())
}
