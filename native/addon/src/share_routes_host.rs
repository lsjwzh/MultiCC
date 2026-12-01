//! Share HTTP composition and recipient authority. Stores remain injected ports.
use crate::event_push_ports::util::*;
use crate::lifecycle_support::freeze;
use napi_derive::napi;
const CREATE_ERRORS: &[&str] = &[
    "invalid share expiry",
    "invalid share base url",
    "operate share requires a password",
    "no messages to share",
    "share password is too long",
];
fn deps(value: L<'_>) -> Result<L<'_>> {
    if !value.truthy()? || !object(value)? {
        return Err(value.type_error("share route dependencies are required"));
    }
    for key in [
        "access",
        "authCookieValue",
        "cookieName",
        "create",
        "createMessageShare",
        "get",
        "listForSession",
        "remove",
        "verifyPassword",
    ] {
        if !value.get(c"share")?.truthy()?
            || !callable(value.get(c"share")?.get_key(text(value, key)?)?)?
        {
            return Err(value.type_error(&format!("share route dependency missing: share.{key}")));
        }
    }
    if !value.get(c"persistedSessions")?.truthy()?
        || !callable(value.get(c"persistedSessions")?.get(c"get")?)?
    {
        return Err(value.type_error("share route dependency missing: persistedSessions"));
    }
    for key in ["loadChatHistory", "paginateChatHistory", "parseCookies"] {
        if !callable(value.get_key(text(value, key)?)?)? {
            return Err(value.type_error(&format!("share route dependency missing: {key}")));
        }
    }
    Ok(value)
}
fn create_message(error: L<'_>) -> Result<L<'_>> {
    if error.truthy()? && error.get(c"message")?.kind()? == sys::ValueType::napi_string {
        call(error.get(c"message")?, c"trim", &[])
    } else {
        text(error, "")
    }
}
fn input_error(error: L<'_>) -> Result<bool> {
    Ok(CREATE_ERRORS.contains(&s(create_message(error)?)?.as_str()))
}
fn public_error<'a>(p: L<'a>, error: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    let message = create_message(error)?;
    if CREATE_ERRORS.contains(&s(message)?.as_str()) {
        Ok(message)
    } else {
        p.get(c"sanitizePublicText")?
            .call_plain(&[text(p, "")?, fallback])
    }
}
fn request_base(req: L<'_>) -> Result<L<'_>> {
    let forwarded = call(
        call(
            call(
                string(or(
                    call(req, c"get", &[text(req, "x-forwarded-proto")?])?,
                    text(req, "")?,
                )?)?,
                c"split",
                &[text(req, ",")?],
            )?
            .element(0)?,
            c"trim",
            &[],
        )?,
        c"toLowerCase",
        &[],
    )?;
    let protocol = if eq(forwarded, "https")? || eq(forwarded, "http")? {
        forwarded
    } else {
        req.get(c"protocol")?
    };
    cat(
        req,
        &[
            protocol,
            text(req, "://")?,
            call(req, c"get", &[text(req, "host")?])?,
        ],
    )
}
fn public_base(body: L<'_>) -> Result<L<'_>> {
    let raw = if body.truthy()? {
        body.get(c"publicBaseUrl")?
    } else {
        body
    };
    if raw.nullish()? || eq(raw, "")? {
        return null(body);
    }
    let value = call(string(raw)?, c"trim", &[])?;
    if !value.truthy()? || length(value)? > 2048 {
        return flag(body, false);
    }
    let Some(parsed) = body.catch(|| body.global()?.get(c"URL")?.construct(&[value]))? else {
        return flag(body, false);
    };
    if (!eq(parsed.get(c"protocol")?, "http:")? && !eq(parsed.get(c"protocol")?, "https:")?)
        || parsed.get(c"username")?.truthy()?
        || parsed.get(c"password")?.truthy()?
    {
        return flag(body, false);
    }
    parsed.get(c"origin")
}
fn with_url<'a>(req: L<'a>, record: L<'a>) -> Result<L<'a>> {
    let out = fields(
        req,
        &[
            ("token", record.get(c"token")?),
            ("sessionId", record.get(c"sessionId")?),
            ("access", record.get(c"access")?),
            ("type", or(record.get(c"type")?, text(req, "session")?)?),
            ("messageCount", record.get(c"messageCount")?),
            (
                "hasPassword",
                flag(req, record.get(c"hasPassword")?.truthy()?)?,
            ),
            ("expiresAt", or(record.get(c"expiresAt")?, null(req)?)?),
            ("createdAt", record.get(c"createdAt")?),
            ("label", or(record.get(c"label")?, null(req)?)?),
            (
                "publicBaseUrl",
                or(record.get(c"publicBaseUrl")?, null(req)?)?,
            ),
        ],
    )?;
    let base = record.get(c"publicBaseUrl")?;
    let base = if base.truthy()? {
        base
    } else {
        request_base(req)?
    };
    out.set(
        c"url",
        cat(req, &[base, text(req, "/share/")?, record.get(c"token")?])?,
    )?;
    Ok(out)
}
fn fail<'a>(res: L<'a>, status: f64, error: L<'a>) -> Result<L<'a>> {
    call(
        call(res, c"status", &[num(res, status)?])?,
        c"json",
        &[fields(res, &[("error", error)])?],
    )
}
fn refused<'a>(res: L<'a>, status: f64, message: &str) -> Result<L<'a>> {
    fail(res, status, text(res, message)?)
}
fn unexpected<'a>(p: L<'a>, res: L<'a>, operation: &str, error: L<'a>) -> Result<L<'a>> {
    let deps = p.get(c"deps")?;
    let logger = deps.get(c"logger")?;
    if logger.truthy()? && callable(logger.get(c"error")?)? {
        let name = if error.truthy()? {
            error.get(c"name")?
        } else {
            error
        };
        let kind = if name.truthy()? {
            slice(string(error.get(c"name")?)?, 0., Some(80.))?
        } else {
            text(p, "Error")?
        };
        call(
            logger,
            c"error",
            &[
                text(p, "share_route_failure")?,
                fields(
                    p,
                    &[("operation", text(p, operation)?), ("errorType", kind)],
                )?,
            ],
        )?;
    }
    refused(res, 500., &format!("{operation} failed"))
}
fn safe<'a, F>(p: L<'a>, res: L<'a>, operation: &str, f: F) -> Result<L<'a>>
where
    F: FnOnce() -> Result<L<'a>>,
{
    match f() {
        Ok(v) => Ok(v),
        Err(e) => unexpected(p, res, operation, caught_value(p, e)?),
    }
}
fn create<'a>(p: L<'a>, req: L<'a>, res: L<'a>, messages: bool) -> Result<L<'a>> {
    let deps = p.get(c"deps")?;
    let share = p.get(c"share")?;
    let session = call(
        deps.get(c"persistedSessions")?,
        c"get",
        &[req.get(c"params")?.get(c"id")?],
    )?;
    if !session.truthy()? {
        return refused(res, 404., "session not found");
    }
    if !messages && eq(session.get(c"type")?, "aux")? {
        return refused(res, 400., "cannot share system session");
    }
    let body = or(req.get(c"body")?, obj(p)?)?;
    let mut picked = array(p)?;
    if messages {
        let history = call(deps, c"loadChatHistory", &[req.get(c"params")?.get(c"id")?]);
        let history = match history {
            Ok(v) => v,
            Err(e) => return unexpected(p, res, "share history read", caught_value(p, e)?),
        };
        let indices = if call(
            p.global()?.get(c"Array")?,
            c"isArray",
            &[body.get(c"indices")?],
        )?
        .truthy()?
        {
            body.get(c"indices")?
        } else {
            array(p)?
        };
        let mapped = call(
            indices,
            c"map",
            &[function(history, "", 1, 1, |history, a| {
                history.get_key(a[0])
            })?],
        )?;
        picked = call(mapped, c"filter", &[p.global()?.get(c"Boolean")?])?;
        if length(picked)? == 0 {
            return refused(res, 400., "no valid messages selected");
        }
    }
    let base = public_base(body)?;
    if base.equals(flag(p, false)?)? {
        return refused(res, 400., "publicBaseUrl must be an http(s) URL");
    }
    let result = (|| {
        let options = obj(p)?;
        if !messages {
            options.set(c"access", body.get(c"access")?)?;
        }
        options.set(c"password", body.get(c"password")?)?;
        options.set(c"expiresAt", body.get(c"expiresAt")?)?;
        let label = body.get(c"label")?;
        let label = if label.truthy()? {
            label
        } else {
            let value = session.get(c"label")?;
            if value.truthy()? {
                value
            } else {
                session.get(c"id")?
            }
        };
        options.set(c"label", label)?;
        if base.truthy()? {
            options.set(c"publicBaseUrl", base)?;
        }
        let record = if messages {
            call(
                share,
                c"createMessageShare",
                &[session.get(c"id")?, picked, options],
            )?
        } else {
            call(share, c"create", &[session.get(c"id")?, options])?
        };
        let out = fields(p, &[("ok", flag(p, true)?)])?;
        out.spread_from(with_url(req, record)?)?;
        call(res, c"json", &[out])
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            let e = caught_value(p, e)?;
            let operation = if messages {
                "message share creation"
            } else {
                "share creation"
            };
            if input_error(e)? {
                fail(
                    res,
                    400.,
                    public_error(
                        p.get(c"ports")?,
                        e,
                        text(p, &format!("{operation} failed"))?,
                    )?,
                )
            } else {
                unexpected(p, res, operation, e)
            }
        }
    }
}
fn opened<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let share = p.get(c"share")?;
    let record = call(share, c"get", &[req.get(c"params")?.get(c"token")?])?;
    if !record.truthy()? {
        refused(res, 404., "share not found or expired")?;
        return null(p);
    }
    let authority = call(
        share,
        c"access",
        &[
            req.get(c"params")?.get(c"token")?,
            fields(
                p,
                &[(
                    "cookies",
                    call(
                        p.get(c"deps")?,
                        c"parseCookies",
                        &[req.get(c"headers")?.get(c"cookie")?],
                    )?,
                )],
            )?,
        ],
    )?;
    if !authority.truthy()? {
        call(
            call(res, c"status", &[num(p, 401.)?])?,
            c"json",
            &[fields(p, &[("needPassword", flag(p, true)?)])?],
        )?;
        return null(p);
    }
    fields(p, &[("record", record), ("authority", authority)])
}
fn read<'a>(p: L<'a>, req: L<'a>, res: L<'a>, mode: &str) -> Result<L<'a>> {
    safe(p, res, &format!("shared {mode} read"), || {
        let open = opened(p, req, res)?;
        if !open.truthy()? {
            return undef(p);
        }
        let record = open.get(c"record")?;
        let deps = p.get(c"deps")?;
        if eq(record.get(c"type")?, "messages")? {
            let value = if mode == "history" {
                fields(p, &[("messages", array(p)?), ("hasMore", flag(p, false)?)])?
            } else {
                fields(
                    p,
                    &[
                        ("access", text(p, "view")?),
                        ("type", text(p, "messages")?),
                        ("label", or(record.get(c"label")?, text(p, "消息分享")?)?),
                        ("messages", or(record.get(c"messages")?, array(p)?)?),
                    ],
                )?
            };
            return call(res, c"json", &[value]);
        }
        if mode == "history" {
            let options = fields(p, &[("includeHidden", flag(p, false)?)])?;
            for key in [c"before", c"around", c"limit"] {
                let v = req.get(c"query")?.get(key)?;
                options.set(key, if v.truthy()? { string(v)? } else { v })?;
            }
            let page = call(
                deps,
                c"paginateChatHistory",
                &[record.get(c"sessionId")?, options],
            )?;
            let response = fields(
                p,
                &[
                    ("messages", page.get(c"messages")?),
                    ("hasMore", page.get(c"hasMore")?),
                ],
            )?;
            if req.get(c"query")?.get(c"around")?.truthy()? {
                response.set(c"found", flag(p, truth(page.get(c"found")?)?)?)?;
                response.set(c"hasNewer", flag(p, truth(page.get(c"hasNewer")?)?)?)?;
            }
            return call(res, c"json", &[response]);
        }
        let session = call(
            deps.get(c"persistedSessions")?,
            c"get",
            &[record.get(c"sessionId")?],
        )?;
        if !session.truthy()? {
            return refused(res, 404., "session no longer exists");
        }
        let label = if mode == "entry" {
            record.get(c"label")?
        } else {
            undef(p)?
        };
        let label = if label.truthy()? {
            label
        } else {
            let label = session.get(c"label")?;
            if label.truthy()? {
                label
            } else {
                record.get(c"sessionId")?
            }
        };
        let response = fields(
            p,
            &[
                ("access", open.get(c"authority")?.get(c"access")?),
                ("type", text(p, "session")?),
                ("sessionId", record.get(c"sessionId")?),
                ("label", label),
                ("cli", or(session.get(c"cli")?, text(p, "claude")?)?),
            ],
        )?;
        if mode == "session" {
            response.set(
                c"messages",
                p.get(c"viewHistory")?
                    .call_plain(&[record.get(c"sessionId")?])?,
            )?;
        }
        call(res, c"json", &[response])
    })
}
fn auth<'a>(p: L<'a>, req: L<'a>, res: L<'a>) -> Result<L<'a>> {
    let token = req.get(c"params")?.get(c"token")?;
    safe(p, res, "share authentication", || {
        let share = p.get(c"share")?;
        let record = call(share, c"get", &[token])?;
        if !record.truthy()? {
            return refused(res, 404., "share not found or expired");
        }
        if !call(
            share,
            c"verifyPassword",
            &[token, or(req.get(c"body")?, obj(p)?)?.get(c"password")?],
        )?
        .truthy()?
        {
            return refused(res, 403., "密码错误");
        }
        call(
            res,
            c"setHeader",
            &[
                text(p, "Set-Cookie")?,
                cat(
                    p,
                    &[
                        call(share, c"cookieName", &[token])?,
                        text(p, "=")?,
                        call(share, c"authCookieValue", &[record])?,
                        text(p, "; Path=/; HttpOnly; SameSite=Lax; Max-Age=")?,
                        p.get(c"cookieAge")?,
                    ],
                )?,
            ],
        )?;
        call(
            res,
            c"json",
            &[fields(
                p,
                &[("ok", flag(p, true)?), ("access", record.get(c"access")?)],
            )?],
        )
    })
}
fn mount<'a>(p: L<'a>, app: L<'a>) -> Result<L<'a>> {
    for key in [c"get", c"post", c"delete"] {
        if !app.truthy()? || !callable(app.get(key)?)? {
            return Err(p.type_error(&format!(
                "Express app.{} is required",
                key.to_str().unwrap()
            )));
        }
    }
    for (verb, path, name) in [
        (c"post", "/api/sessions/:id/share", c"createSessionShare"),
        (c"get", "/api/sessions/:id/shares", c"listSessionShares"),
        (
            c"delete",
            "/api/sessions/:id/share/:token",
            c"revokeSessionShare",
        ),
        (
            c"post",
            "/api/sessions/:id/share-messages",
            c"createMessageShare",
        ),
        (c"post", "/api/share/:token/auth", c"authenticateShare"),
        (c"get", "/api/share/:token/entry", c"readShareEntry"),
        (c"get", "/api/share/:token/history", c"readSharedHistory"),
        (c"get", "/api/share/:token/session", c"readSharedSession"),
    ] {
        call(app, verb, &[text(p, path)?, p.get(c"api")?.get(name)?])?;
    }
    undef(p)
}
fn routes<'a>(ports: L<'a>, raw: L<'a>) -> Result<L<'a>> {
    let deps = deps(raw)?;
    let share = deps.get(c"share")?;
    let view = if callable(deps.get(c"viewChatHistory")?)? {
        deps.get(c"viewChatHistory")?
    } else {
        deps.get(c"loadChatHistory")?
    };
    let age = deps.get(c"cookieMaxAgeSeconds")?;
    let age = if integer(age)? && deps.get(c"cookieMaxAgeSeconds")?.number()? > 0. {
        deps.get(c"cookieMaxAgeSeconds")?
    } else {
        num(ports, 604800.)?
    };
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", deps),
            ("share", share),
            ("viewHistory", view),
            ("cookieAge", age),
        ],
    )?;
    let out = methods(
        p,
        &[
            ("authenticateShare", 2, |p, a| auth(p, a[0], a[1])),
            ("createMessageShare", 2, |p, a| create(p, a[0], a[1], true)),
            ("createSessionShare", 2, |p, a| create(p, a[0], a[1], false)),
            ("listSessionShares", 2, |p, a| {
                safe(p, a[1], "share listing", || {
                    let records = call(
                        p.get(c"share")?,
                        c"listForSession",
                        &[a[0].get(c"params")?.get(c"id")?],
                    )?;
                    let shares = call(
                        records,
                        c"map",
                        &[function(a[0], "", 1, 1, |req, a| with_url(req, a[0]))?],
                    )?;
                    call(a[1], c"json", &[fields(p, &[("shares", shares)])?])
                })
            }),
            ("mountRoutes", 1, |p, a| mount(p, a[0])),
            ("readShareEntry", 2, |p, a| read(p, a[0], a[1], "entry")),
            ("readSharedHistory", 2, |p, a| {
                read(p, a[0], a[1], "history")
            }),
            ("readSharedSession", 2, |p, a| {
                read(p, a[0], a[1], "session")
            }),
            ("revokeSessionShare", 2, |p, a| {
                safe(p, a[1], "share revoke", || {
                    let req = a[0];
                    let res = a[1];
                    let share = p.get(c"share")?;
                    let record = call(share, c"get", &[req.get(c"params")?.get(c"token")?])?;
                    if record.truthy()?
                        && !record
                            .get(c"sessionId")?
                            .equals(req.get(c"params")?.get(c"id")?)?
                    {
                        return refused(res, 400., "token does not belong to this session");
                    }
                    call(
                        res,
                        c"json",
                        &[fields(
                            p,
                            &[(
                                "ok",
                                call(share, c"remove", &[req.get(c"params")?.get(c"token")?])?,
                            )],
                        )?],
                    )
                })
            }),
        ],
    )?;
    p.set(c"api", out)?;
    freeze(out)
}
#[napi]
pub fn share_routes_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = methods(
        p,
        &[
            ("assertShareRouteDeps", 1, |_, a| deps(a[0])),
            ("createShareRoutes", 1, |p, a| routes(p, a[0])),
            ("mountShareRoutes", 2, |p, a| {
                let routes = routes(p, a[1])?;
                call(routes, c"mountRoutes", &[a[0]])?;
                Ok(routes)
            }),
            ("isCreateInputError", 1, |p, a| flag(p, input_error(a[0])?)),
            ("publicCreateError", 2, |p, a| public_error(p, a[0], a[1])),
            ("requestBaseUrl", 1, |_, a| request_base(a[0])),
            ("requestPublicBaseUrl", 1, |_, a| public_base(a[0])),
            ("withShareUrl", 2, |_, a| with_url(a[0], a[1])),
        ],
    )?;
    out.set(c"SHARE_COOKIE_MAX_AGE_SECONDS", num(p, 604800.)?)?;
    out.set(c"MAX_PUBLIC_BASE_URL_LENGTH", num(p, 2048.)?)?;
    Ok(out.raw())
}
