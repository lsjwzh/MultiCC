//! HTTP and socket effects for the machine registry. The registry and upstream
//! transport are in multicc_core::machines; Express owns parsing and dispatch.
use crate::host_api::*;
use napi_derive::napi;

fn addon(s: L<'_>) -> Result<L<'_>> {
    let native = s.get(c"native")?.call_plain(&[])?;
    if !callable(native.optional(c"machineOperation")?)? {
        return Err(napi::Error::from_reason("machine_native_unavailable"));
    }
    Ok(native)
}
fn unavailable(s: L<'_>) -> Result<L<'_>> {
    fields(
        s,
        &[
            ("status", num(s, 503.)?),
            (
                "data",
                fields(
                    s,
                    &[
                        ("code", text(s, "machine_native_unavailable")?),
                        (
                            "error",
                            text(s, "多电脑组件尚未就绪，请更新后手动重启服务")?,
                        ),
                    ],
                )?,
            ),
        ],
    )
}
fn operate<'a>(s: L<'a>, op: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let result = async_result(s, || {
        call(
            addon(s)?,
            c"machineOperation",
            &[
                s.get(c"root")?,
                op,
                json_call(s, c"stringify", default_object(input)?)?,
            ],
        )
    })?;
    let parsed = then(result, s, |s, a| json_call(s, c"parse", a[0]))?;
    recover(parsed, s, |s, _| unavailable(s))
}
fn active(s: L<'_>, id: L<'_>) -> Result<bool> {
    Ok(
        s.catch(|| call(addon(s)?, c"machineGrantActive", &[s.get(c"root")?, id]))?
            .is_some_and(|v| v.is_true().unwrap_or(false)),
    )
}
fn close_revoked(s: L<'_>) -> Result<()> {
    let wss = s.get(c"getWss")?;
    if wss.undefined()? {
        return Ok(());
    }
    let clients = wss.call_plain(&[])?.optional(c"clients")?;
    if clients.truthy()? {
        clients.for_each(|ws| {
            let grant = ws.get(c"_machineGrantId")?;
            if grant.truthy()? && !active(s, grant)? {
                call(ws, c"close", &[num(s, 4003.)?, text(s, "电脑授权已撤销")?])?;
            }
            Ok(())
        })?;
    }
    Ok(())
}
fn buffer(v: L<'_>) -> Result<L<'_>> {
    call(
        v.global()?.get(c"Buffer")?,
        c"from",
        &[v, text(v, "base64")?],
    )
}
fn respond<'a>(res: L<'a>, r: L<'a>) -> Result<L<'a>> {
    call(
        res,
        c"set",
        &[text(res, "Cache-Control")?, text(res, "no-store")?],
    )?;
    let body = r.get(c"body")?;
    if !body.undefined()? {
        let h = r.get(c"headers")?;
        if h.truthy()? {
            call(res.global()?.get(c"Object")?, c"entries", &[h])?.for_each(|entry| {
                call(res, c"set", &[entry.element(0)?, entry.element(1)?])?;
                Ok(())
            })?;
        }
        return call(
            call(res, c"status", &[r.get(c"status")?])?,
            c"send",
            &[buffer(body)?],
        );
    }
    call(
        call(res, c"status", &[r.get(c"status")?])?,
        c"json",
        &[r.get(c"data")?],
    )
}
fn stream<'a>(s: L<'a>, req: L<'a>, res: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let callback = function(res, "machineEvent", 2, 2, |res, a| {
        if a[0].truthy()?
            || res.get(c"destroyed")?.truthy()?
            || res.get(c"writableEnded")?.truthy()?
        {
            return flag(res, false);
        }
        let evt = json_call(res, c"parse", a[1])?;
        if evt.get(c"status")?.truthy()? {
            let r = call(res, c"status", &[evt.get(c"status")?])?;
            let r = call(r, c"set", &[evt.get(c"headers")?])?;
            call(
                r,
                c"set",
                &[text(res, "Cache-Control")?, text(res, "no-store")?],
            )?;
            call(res, c"flushHeaders", &[])?;
        }
        if evt.get(c"body")?.truthy()? {
            call(res, c"write", &[buffer(evt.get(c"body")?)?])?;
        }
        flag(res, res.get(c"writableLength")?.number()? < 1048576.)
    })?;
    let output = async_result(s, || {
        call(
            addon(s)?,
            c"machineEventStream",
            &[
                s.get(c"root")?,
                json_call(req, c"stringify", target)?,
                callback,
            ],
        )
    })?;
    let sent = then(output, res, |res, a| {
        if res.get(c"headersSent")?.truthy()? {
            call(res, c"end", &[])
        } else {
            respond(res, json_call(res, c"parse", a[0])?)
        }
    })?;
    recover(sent, res, |res, _| {
        if res.get(c"headersSent")?.truthy()? {
            call(res, c"end", &[])
        } else {
            respond(
                res,
                fields(
                    res,
                    &[
                        ("status", num(res, 503.)?),
                        (
                            "data",
                            fields(res, &[("error", text(res, "电脑实时连接不可用")?)])?,
                        ),
                    ],
                )?,
            )
        }
    })
}
fn proxy<'a>(s: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let headers = req.get(c"headers")?;
    let target = fields(
        s,
        &[
            ("id", req.get(c"params")?.get(c"machineId")?),
            ("path", req.get(c"url")?),
        ],
    )?;
    let accept = headers.get(c"accept")?;
    if req.get(c"method")?.is_string("GET")?
        && !accept.nullish()?
        && call(accept, c"includes", &[text(s, "text/event-stream")?])?.truthy()?
    {
        return stream(s, req, res, target);
    }
    target.set(c"method", req.get(c"method")?)?;
    target.set(c"headers", headers)?;
    let body = req.get(c"body")?;
    if call(s.global()?.get(c"Buffer")?, c"isBuffer", &[body])?.truthy()? {
        target.set(c"body", call(body, c"toString", &[text(s, "base64")?])?)?;
    }
    then(operate(s, text(s, "proxy")?, target)?, res, |res, a| {
        respond(res, a[0])
    })
}
fn handle<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let (op, req, res) = (fold_string(a[0])?, a[1], a[2]);
    if op == "proxy" {
        return proxy(s, req, res);
    }
    let body = req.get(c"body")?;
    let params = req.get(c"params")?;
    let auth = s.get(c"auth")?;
    let mut name = op.as_str();
    let input = match op.as_str() {
        "pair" => {
            let token = req.get(c"headers")?.get(c"x-access-token")?;
            if !call(auth, c"verifyAccessToken", &[token])?.truthy()? {
                return error(
                    res,
                    403,
                    "目标电脑访问密码不正确，或尚未设置访问密码",
                    false,
                );
            }
            body
        }
        "disconnect" => {
            let grant = req.get(c"machineGrantId")?;
            if !grant.truthy()? {
                return error(res, 403, "缺少电脑授权", false);
            }
            name = "revoke";
            fields(s, &[("id", grant)])?
        }
        "revoke" => fields(s, &[("id", params.get(c"grantId")?)])?,
        "rename" => {
            let v = spread(body)?;
            v.set(c"id", params.get(c"machineId")?)?;
            v
        }
        "remove" => fields(s, &[("id", params.get(c"machineId")?)])?,
        "websocket" => fields(
            s,
            &[
                ("id", params.get(c"machineId")?),
                ("path", body.optional(c"path")?),
            ],
        )?,
        _ => {
            if body.truthy()? {
                body
            } else {
                fields(s, &[])?
            }
        }
    };
    let result = operate(s, text(s, name)?, input)?;
    let ctx = fields(s, &[("owner", s), ("op", a[0]), ("res", res), ("req", req)])?;
    then(result, ctx, |ctx, a| {
        let s = ctx.get(c"owner")?;
        let res = ctx.get(c"res")?;
        let r = a[0];
        match fold_string(ctx.get(c"op")?)?.as_str() {
            "pair" | "disconnect" | "revoke" => close_revoked(s)?,
            "websocket" if r.get(c"status")?.is_number(200.)? => {
                let id = ctx.get(c"req")?.get(c"params")?.get(c"machineId")?;
                let path = text(s, &format!("/ws/machines/{}", fold_string(id)?))?;
                let upstream = r.get(c"data")?;
                let issued = call(
                    s.get(c"auth")?,
                    c"issueWsTicket",
                    &[
                        path,
                        fields(s, &[("machineId", id), ("upstream", upstream)])?,
                    ],
                )?;
                let dto = spread(issued)?;
                dto.set(c"path", upstream.get(c"path")?)?;
                dto.set(c"proxyPath", path)?;
                return respond(res, fields(s, &[("status", num(s, 200.)?), ("data", dto)])?);
            }
            _ => {}
        }
        respond(res, r)
    })
}
#[napi]
pub fn machine_runtime_owner(
    env: Env,
    opts: Unknown<'_>,
    native: Unknown<'_>,
) -> Result<sys::napi_value> {
    let d = L::new(&env, opts);
    let s = fields(
        d,
        &[
            ("native", L::new(&env, native)),
            ("root", d.get(c"root")?),
            ("auth", d.get(c"authSecurity")?),
            ("getWss", d.get(c"getWss")?),
        ],
    )?;
    Ok(defaulted_methods(
        s,
        &[
            ("operate", 1, 2, |s, a| operate(s, a[0], a[1])),
            ("authorize", 1, 1, |s, a| {
                let req = a[0];
                let grant = req.get(c"headers")?.get(c"x-multicc-machine-grant")?;
                if !grant.truthy()? {
                    return flag(s, false);
                }
                let value = s.catch(|| {
                    let id = call(
                        addon(s)?,
                        c"authorizeMachineRequest",
                        &[
                            s.get(c"root")?,
                            grant,
                            req.get(c"method")?,
                            req.get(c"originalUrl")?,
                        ],
                    )?;
                    req.assign(c"machineGrantId", id)?;
                    id.truthy()
                })?;
                flag(s, value.unwrap_or(false))
            }),
            ("active", 1, 1, |s, a| flag(s, active(s, a[0])?)),
            ("closeRevoked", 0, 0, |s, _| {
                close_revoked(s)?;
                undef(s)
            }),
            ("handle", 3, 3, handle),
        ],
    )?
    .raw())
}
