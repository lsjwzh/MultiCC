//! Release asset and history compatibility handlers called by the Rust front door.
mod response;
use crate::event_push_ports::util::*;
use napi_derive::napi;

const HOST_PATH: &str = "/api/__host/release-history";
fn operations(p: L<'_>) -> Result<L<'_>> {
    let ops = obj(p)?;
    for (name, verb, path, params) in [
        ("apk-info", "GET", "/api/apk-info", &[][..]),
        ("ios-ota-info", "GET", "/api/ios-ota-info", &[]),
        ("ios-ota-manifest", "GET", "/ios-ota/manifest.plist", &[]),
        ("udid-profile", "GET", "/ios-ota/udid.mobileconfig", &[]),
        (
            "udid-result",
            "GET",
            "/ios-ota/udid/result/:token",
            &["token"],
        ),
        (
            "udid-callback",
            "POST",
            "/ios-ota/udid/callback/:token",
            &["token"],
        ),
        (
            "message-delete",
            "DELETE",
            "/api/sessions/:id/messages/:msgId",
            &["id", "msgId"],
        ),
        (
            "context-level",
            "GET",
            "/api/sessions/:id/context-level",
            &["id"],
        ),
        ("apk-download", "GET", "/multicc.apk", &[]),
    ] {
        ops.set_key(
            text(p, name)?,
            fields(
                p,
                &[
                    ("method", text(p, verb)?),
                    ("path", text(p, path)?),
                    ("params", strings(p, params)?),
                ],
            )?,
        )?
    }
    Ok(ops)
}
fn raw<'a>(req: L<'a>, state: L<'a>) -> Result<()> {
    if !object(state)? || state.nullish()? {
        return Ok(());
    }
    let kind = state.get(c"kind")?;
    if kind.is_string("buffer")? {
        req.set(
            c"body",
            call(
                req.global()?.get(c"Buffer")?,
                c"from",
                &[
                    string(or(state.get(c"base64")?, text(req, "")?)?)?,
                    text(req, "base64")?,
                ],
            )?,
        )?
    } else if kind.is_string("error")? {
        req.set(
            c"rawBodyError",
            or(num(req, state.get(c"status")?.number()?)?, num(req, 400.)?)?,
        )?
    } else if kind.is_string("parsed")? {
        req.set(c"body", with_default(req.get(c"body")?, null(req)?)?)?
    } else {
        req.delete(c"body")?;
    }
    Ok(())
}
fn as_object(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? {
        Ok(v)
    } else {
        obj(v)
    }
}
fn invoke_op<'a>(s: L<'a>, body: L<'a>) -> Result<L<'a>> {
    let p = root(s)?;
    let op = body.get(c"op")?;
    let spec = p.get(c"ops")?.get_key(string(op)?)?;
    if !spec.truthy()? {
        return p.get(c"unknown");
    }
    let method = spec.get(c"method")?;
    let path = spec.get(c"path")?;
    let h = get(s.get(c"handlers")?, cat(s, &[method, text(s, " ")?, path])?)?;
    if !callable(h)? {
        return p.get(c"unknown");
    }
    let params = obj(s)?;
    spec.get(c"params")?
        .for_each(|key| params.set_key(key, body.get_key(key)?))?;
    let headers = as_object(body.get(c"headers")?)?;
    let local = body.get(c"local")?.is_true()?;
    let url = body.get(c"originalUrl")?;
    let request_id = body.get(c"requestId")?;
    let req = fields(
        s,
        &[
            ("method", method),
            ("path", path),
            (
                "originalUrl",
                if url.kind()? == sys::ValueType::napi_string {
                    url
                } else {
                    path
                },
            ),
            ("params", params),
            ("query", as_object(body.get(c"query")?)?),
            ("body", with_default(body.get(c"body")?, null(s)?)?),
            ("headers", headers),
            ("protocol", text(s, "http")?),
            ("local", flag(s, local)?),
            (
                "socket",
                fields(
                    s,
                    &[(
                        "remoteAddress",
                        text(s, if local { "127.0.0.1" } else { "203.0.113.9" })?,
                    )],
                )?,
            ),
            (
                "id",
                if request_id.kind()? == sys::ValueType::napi_string {
                    request_id
                } else {
                    undef(s)?
                },
            ),
            (
                "get",
                function(headers, "get", 1, 1, |h, a| {
                    h.get_key(call(string(a[0])?, c"toLowerCase", &[])?)
                })?,
            ),
        ],
    )?;
    if op.is_string("udid-callback")? {
        raw(req, body.get(c"rawBody")?)?
    }
    let result = async_result(s, || response::run(p, h, req))?;
    recover(result, op, |op, a| {
        let cause = a[0];
        log(
            op.global()?.get(c"console")?,
            c"error",
            &[cat(
                op,
                &[
                    text(op, "[release-history-host] ")?,
                    op,
                    text(op, " threw: ")?,
                    string(or(cause.optional(c"stack")?, cause)?)?,
                ],
            )?],
        )?;
        response::thrown(cause)
    })
}
fn mount<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    if !callable(app.optional(c"post")?)? {
        return Err(s.type_error("[release-history-host] Express app is required"));
    }
    let allowed = or(
        default_object(a[1])?.get(c"isLocal")?,
        root(s)?.get(c"isLocal")?,
    )?;
    let state = copy(s, &[("local", allowed)])?;
    let handler = function(state, "releaseHistory", 2, 2, |s, a| {
        let req = a[0];
        let res = a[1];
        if !s.get(c"local")?.call_plain(&[req])?.truthy()? {
            return error(res, 404, "not found", false);
        }
        let body = req.get(c"body")?;
        let body = if object(body)? && !body.nullish()? && !body.is_array()? {
            body
        } else {
            obj(s)?
        };
        let ctx = copy(s, &[("body", body), ("res", res)])?;
        let work = then(resolved(undef(s)?)?, ctx, |ctx, _| {
            invoke_op(ctx, ctx.get(c"body")?)
        })?;
        let ok = function(ctx, "reply", 1, 1, |ctx, a| {
            let res = ctx.get(c"res")?;
            if a[0].equals(root(ctx)?.get(c"unknown")?)? {
                return error(res, 400, "unknown host operation", false);
            }
            send(
                res,
                None,
                fields(
                    res,
                    &[
                        ("ok", flag(res, true)?),
                        ("value", with_default(a[0], null(res)?)?),
                    ],
                )?,
            )
        })?;
        let fail = function(ctx, "failed", 1, 1, |ctx, a| {
            let op = ctx.get(c"body")?.get(c"op")?;
            let detail = or(a[0].optional(c"message")?, a[0])?;
            log(
                ctx.global()?.get(c"console")?,
                c"error",
                &[cat(
                    ctx,
                    &[
                        text(ctx, "[release-history-host] ")?,
                        string(op)?,
                        text(ctx, " failed: ")?,
                        string(detail)?,
                    ],
                )?],
            )?;
            error(ctx.get(c"res")?, 500, "internal_error", false)
        })?;
        call(work, c"then", &[ok, fail])
    })?;
    call(app, c"post", &[text(s, HOST_PATH)?, handler])?;
    undef(s)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = default_object(a[0])?;
    let chat = deps.get(c"chatHistory")?;
    if !callable(chat.optional(c"mountRoutes")?)? {
        return Err(p.type_error("[release-history-host] chat history runtime is required"));
    }
    let asset = pick(deps, &[c"apkDistribution", c"iosOta"])?;
    if !asset.get(c"apkDistribution")?.truthy()? || !asset.get(c"iosOta")?.truthy()? {
        return Err(p.type_error("[release-history-host] release asset runtimes are required"));
    }
    let handlers = map(p)?;
    let app = p.get(c"createCaptureApp")?.call_plain(&[handlers])?;
    p.get(c"mountSystemHostRoutes")?
        .call_plain(&[app, copy(asset, &[("iosUdid", deps.get(c"iosUdid")?)])?])?;
    p.get(c"mountApkDownload")?.call_plain(&[app, asset])?;
    call(chat, c"mountRoutes", &[app])?;
    let state = fields(p, &[("ports", p), ("handlers", handlers)])?;
    fields(
        p,
        &[
            ("app", app),
            ("handlers", handlers),
            ("mountRoute", function(state, "mountRoute", 1, 2, mount)?),
        ],
    )
}
#[napi]
pub fn release_history_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let ops = operations(p)?;
    p.set(c"ops", ops)?;
    p.set(
        c"unknown",
        p.global()?
            .get(c"Symbol")?
            .call_plain(&[text(p, "unknown")?])?,
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("createReleaseHistoryHost", 0, 1, create),
            ("runHandler", 2, 2, |p, a| response::run(p, a[0], a[1])),
            ("thrownEnvelope", 1, 1, |_, a| response::thrown(a[0])),
            ("contentTypeOf", 1, 1, |_, a| response::mime(a[0])),
            ("withCharset", 1, 1, |_, a| response::charset(a[0])),
            ("applyRawBody", 2, 2, |p, a| {
                raw(a[0], a[1])?;
                undef(p)
            }),
        ],
    )?;
    for k in [
        c"createApkInfoHandler",
        c"createIosOtaInfoHandler",
        c"mountSystemHostRoutes",
        c"mountApkDownload",
        c"createCaptureApp",
    ] {
        api.set(k, p.get(k)?)?;
    }
    api.set(c"OPS", ops)?;
    api.set(c"HOST_PATH", text(p, HOST_PATH)?)?;
    Ok(api.raw())
}
