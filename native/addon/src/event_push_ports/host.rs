//! Event composition. Node ports provide streams, DNS and application callbacks.
use super::{engine, hub, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    methods(
        p,
        &[
            ("createEventsHost", 1, |p, a| create(p, a[0])),
            ("readJsonFile", 1, |p, a| read(p, a[0])),
        ],
    )
}
fn read<'a>(p: L<'a>, file: L<'a>) -> Result<L<'a>> {
    match read_json(p, file) {
        Ok(v) => Ok(v),
        Err(e) => {
            let error = caught_value(p, e)?;
            if error.truthy()? && eq(error.get(c"code")?, "ENOENT")? {
                null(p)
            } else {
                Err(error.throw_error())
            }
        }
    }
}
fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("deps", deps),
            ("sessions", deps.get(c"persistedSessions")?),
            ("bus", deps.get(c"bus")?),
            ("chats", deps.get(c"chatSessions")?),
            ("logger", deps.get(c"logger")?),
            ("rulesFile", deps.get(c"rulesFile")?),
        ],
    )?;
    let h = hub::create(
        p,
        &mut [fields(
            p,
            &[
                ("bus", state.get(c"bus")?),
                ("logger", state.get(c"logger")?),
                (
                    "onAchievement",
                    function(
                        state,
                        "onAchievement",
                        2,
                        2,
                        super::employee_distill::enqueue,
                    )?,
                ),
                (
                    "dirIdOf",
                    function(state, "", 1, 1, |p, a| {
                        or(get(p.get(c"sessions")?, a[0])?, obj(p)?)?.get(c"dirId")
                    })?,
                ),
                (
                    "conclusionOf",
                    function(state, "", 1, 1, |p, a| {
                        let deps = p.get(c"deps")?;
                        if deps.get(c"latestAssistantConclusion")?.truthy()? {
                            or(
                                call(
                                    deps,
                                    c"latestAssistantConclusion",
                                    &[a[0], call(root(p)?.get(c"os")?, c"homedir", &[])?],
                                )?,
                                text(p, "")?,
                            )
                        } else {
                            text(p, "")
                        }
                    })?,
                ),
            ],
        )?],
    )?;
    let store = methods(
        state,
        &[
            ("read", 0, |p, _| read(p, p.get(c"rulesFile")?)),
            ("write", 1, |p, a| {
                root(p)?
                    .get(c"writeJson")?
                    .call_plain(&[p.get(c"rulesFile")?, a[0]])
            }),
        ],
    )?;
    let options = fields(
        p,
        &[
            ("hub", h),
            ("persistedSessions", state.get(c"sessions")?),
            ("saveBestEffort", deps.get(c"saveBestEffort")?),
            ("logger", state.get(c"logger")?),
            ("store", store),
        ],
    )?;
    options.set(
        c"notify",
        crate::host_methods::variadic_method(
            &crate::host_methods::env(state),
            state,
            "",
            0,
            |p, a| call(p.get(c"deps")?, c"notify", a),
        )?,
    )?;
    options.set(
        c"resolveSecret",
        function(state, "", 2, 2, |p, a| {
            let value = call(
                p.get(c"deps")?.get(c"secretsVault")?,
                c"reveal",
                &[a[0], copy(a[1], &[("source", text(p, "event_webhook")?)])?],
            )?;
            if value.truthy()? && value.get(c"entry")?.truthy()? {
                value.get(c"entry")?.get(c"value")
            } else {
                null(p)
            }
        })?,
    )?;
    options.set(
        c"lookup",
        function(state, "", 1, 1, |p, a| {
            call(
                root(p)?.get(c"dns")?.get(c"promises")?,
                c"lookup",
                &[a[0], fields(p, &[("all", flag(p, true)?)])?],
            )
        })?,
    )?;
    options.set(c"httpPost", function(state, "postJson", 4, 4, post)?)?;
    options.set(
        c"allowPrivateWebhooks",
        flag(
            p,
            eq(
                root(p)?
                    .get(c"process")?
                    .get(c"env")?
                    .get(c"MULTICC_EVENT_WEBHOOK_ALLOW_PRIVATE")?,
                "1",
            )?,
        )?,
    )?;
    options.set(
        c"createSession",
        function(state, "", 1, 1, |p, a| {
            call(p.get(c"deps")?, c"createChatTask", a)
        })?,
    )?;
    options.set(
        c"sessionInfo",
        function(state, "", 1, 1, |p, a| {
            let r = get(p.get(c"sessions")?, a[0])?;
            if r.truthy()? {
                pick(r, &[c"dirId", c"cli"])
            } else {
                null(p)
            }
        })?,
    )?;
    options.set(
        c"injectPrompt",
        function(state, "", 2, 2, |p, a| {
            async_result(p, || inject(p, a[0], a[1]))
        })?,
    )?;
    let e = engine::create(p, options)?;
    state.set(c"hub", h)?;
    state.set(c"engine", e)?;
    let out = methods(
        state,
        &[
            ("start", 0, |p, _| {
                call(p.get(c"hub")?, c"start", &[])?;
                call(p.get(c"engine")?, c"start", &[])?;
                undef(p)
            }),
            ("stop", 0, |p, _| {
                async_result(p, || {
                    call(p.get(c"engine")?, c"stop", &[])?;
                    call(p.get(c"hub")?, c"stop", &[])?;
                    undef(p)
                })
            }),
            ("forgetSession", 1, |p, a| {
                call(p.get(c"hub")?, c"forgetSession", a)?;
                call(p.get(c"engine")?, c"forgetSession", a)?;
                undef(p)
            }),
        ],
    )?;
    out.set(c"hub", h)?;
    out.set(c"engine", e)?;
    out.freeze()
}
fn inject<'a>(p: L<'a>, sid: L<'a>, prompt: L<'a>) -> Result<L<'a>> {
    let chat = get(p.get(c"chats")?, sid)?;
    if !has(p.get(c"sessions")?, sid)? {
        return refused(p, "target_missing");
    }
    if chat.truthy()? && chat.get(c"isStreaming")?.truthy()? {
        return refused(p, "target_busy");
    }
    let deps = p.get(c"deps")?;
    let opts = fields(p, &[("originTrigger", flag(p, true)?)])?;
    if !deps.get(c"admit")?.truthy()? {
        call(
            p.get(c"bus")?,
            c"emit",
            &[text(p, "chat:run")?, sid, prompt, opts],
        )?;
        return flag(p, true);
    }
    let context = fields(p, &[("state", p), ("sid", sid)])?;
    let attempt = async_result(p, || call(deps, c"admit", &[sid, prompt, opts]))?;
    let finished = then(attempt, p, |p, a| or(a[0], refused(p, "not_admitted")?))?;
    recover(finished, context, |c, a| {
        let p = c.get(c"state")?;
        let logger = p.get(c"logger")?;
        if logger.truthy()? && logger.get(c"warn")?.truthy()? {
            let msg = or(
                if a[0].truthy()? {
                    a[0].get(c"message")?
                } else {
                    a[0]
                },
                a[0],
            )?;
            call(
                logger,
                c"warn",
                &[
                    text(p, "event_inject_admission_failed")?,
                    fields(
                        p,
                        &[
                            ("sessionId", c.get(c"sid")?),
                            ("error", slice(string(msg)?, 0., Some(120.))?),
                        ],
                    )?,
                ],
            )?;
        }
        refused(p, "admission_failed")
    })
}
fn refused<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    fields(p, &[("ok", flag(p, false)?), ("code", text(p, code)?)])
}
fn post<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let frame = fields(
        p,
        &[
            ("ports", root(p)?),
            ("url", a[0]),
            ("headers", a[1]),
            ("body", a[2]),
            ("timeout", a[3]),
        ],
    )?;
    let executor = function(frame, "", 2, 2, |p, a| {
        p.set(c"resolve", a[0])?;
        let transport = root(p)?.get(if eq(p.get(c"url")?.get(c"protocol")?, "https:")? {
            c"https"
        } else {
            c"http"
        })?;
        let opts = fields(
            p,
            &[
                ("method", text(p, "POST")?),
                (
                    "headers",
                    copy(
                        p.get(c"headers")?,
                        &[(
                            "Content-Length",
                            call(
                                p.global()?.get(c"Buffer")?,
                                c"byteLength",
                                &[p.get(c"body")?],
                            )?,
                        )],
                    )?,
                ),
                ("timeout", p.get(c"timeout")?),
            ],
        )?;
        let req = call(
            transport,
            c"request",
            &[
                p.get(c"url")?,
                opts,
                function(p, "", 1, 1, |p, a| {
                    call(a[0], c"resume", &[])?;
                    p.get(c"resolve")?.call_plain(&[a[0].get(c"statusCode")?])?;
                    undef(p)
                })?,
            ],
        )?;
        call(
            req,
            c"on",
            &[
                text(p, "timeout")?,
                function(req, "", 0, 0, |p, _| {
                    let e = error_value(p, "timeout")?;
                    e.set(c"code", text(p, "ETIMEDOUT")?)?;
                    call(p, c"destroy", &[e])
                })?,
            ],
        )?;
        call(req, c"on", &[text(p, "error")?, a[1]])?;
        call(req, c"end", &[p.get(c"body")?])?;
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
