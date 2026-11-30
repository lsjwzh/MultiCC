//! Claude's login terminal lives until a fresh credential is visible.
use super::*;

const ID: &str = "claude-auth-login";

fn open<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    function(
        accounts::account_deps(ports, args[0], "claude")?,
        "openClaudeLoginSession",
        0,
        0,
        |s, _| accounts::terminal(s, undef(s)?, undef(s)?),
    )
}
fn reason<'a>(f: L<'a>, value: L<'a>) -> Result<L<'a>> {
    fields(f, &[("closed", flag(f, false)?), ("reason", value)])
}
fn maybe_close<'a>(state: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let work = async_result(state, || {
        let deps = state.get(c"deps")?;
        let record = call(deps.get(c"persistedSessions")?, c"get", &[text(state, ID)?])?;
        if !record.truthy()? {
            return reason(state, text(state, "no-session")?);
        }
        let frame = fields(
            state,
            &[
                ("state", state),
                ("record", record),
                ("deps", deps),
                ("reason", args[0]),
            ],
        )?;
        let credentials = call(deps.get(c"refresher")?, c"readCredentials", &[])?;
        then(credentials, frame, |f, a| {
            let credentials = a[0];
            if !credentials.get(c"ok")?.truthy()? {
                return reason(f, text(f, "unreadable")?);
            }
            let expiry = credentials.get(c"expiresAt")?;
            let state = f.get(c"state")?;
            if !(expiry.number()? > state.get(c"now")?.call_plain(&[])?.number()?) {
                return reason(f, text(f, "still-expired")?);
            }
            let opened = state.get(c"openedExpiry")?;
            if !opened.nullish()? && expiry.equals(opened)? {
                return reason(f, text(f, "unchanged-credential")?);
            }
            let deps = f.get(c"deps")?;
            let record = f.get(c"record")?;
            let dir = call(deps.get(c"directories")?, c"get", &[record.get(c"dirId")?])?;
            if !dir.truthy()? {
                return reason(f, text(f, "dir-missing")?);
            }
            let options = fields(
                f,
                &[("force", flag(f, true)?), ("removeRecord", flag(f, false)?)],
            )?;
            let destroyed = deps
                .get(c"destroySessionCascade")?
                .call_plain(&[record, dir, options])?;
            then(destroyed, f, |f, a| {
                if !a[0].optional(c"ok")?.truthy()? {
                    return reason(f, or(a[0].optional(c"error")?, text(f, "destroy-failed")?)?);
                }
                let deps = f.get(c"deps")?;
                let remove = function(f, "removeLoginRecord", 1, 1, |f, a| {
                    call(a[0], c"delete", &[text(f, ID)?])
                })?;
                call(
                    deps.get(c"sessionPersistence")?,
                    c"mutate",
                    &[text(f, "runtime.claude-auth-login-close")?, remove],
                )?;
                let append = deps.get(c"appendEvent")?;
                if callable(append)? {
                    let r = f.get(c"record")?;
                    append.call_plain(&[
                        r.get(c"dirId")?,
                        text(f, "session_deleted")?,
                        or(r.get(c"label")?, r.get(c"id")?)?,
                        null(f)?,
                    ])?;
                }
                f.get(c"state")?.set(c"openedExpiry", null(f)?)?;
                fields(
                    f,
                    &[("closed", flag(f, true)?), ("reason", f.get(c"reason")?)],
                )
            })
        })
    })?;
    recover(work, state, |f, a| {
        fields(
            f,
            &[
                ("closed", flag(f, false)?),
                ("reason", text(f, "error")?),
                ("error", a[0].get(c"message")?),
            ],
        )
    })
}
fn closer<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = args[0];
    let now = callable_default(
        deps.get(c"now")?,
        ports.global()?.get(c"Date")?.get(c"now")?,
    )?;
    let state = fields(
        ports,
        &[("deps", deps), ("now", now), ("openedExpiry", null(ports)?)],
    )?;
    methods(
        state,
        &[
            ("noteOpened", 1, |s, a| {
                let finite = call(s.global()?.get(c"Number")?, c"isFinite", &[a[0]])?.is_true()?;
                s.set(c"openedExpiry", if finite { a[0] } else { null(s)? })?;
                undef(s)
            }),
            ("maybeClose", 1, maybe_close),
        ],
    )
}
fn status(f: L<'_>) -> Result<L<'_>> {
    let deps = f.get(c"deps")?;
    let value = call(deps, c"getStatus", &[])?;
    let outcome = value.optional(c"lastOutcome")?.optional(c"outcome")?;
    let needs = outcome.is_string("needs-login")? || outcome.is_string("failed")?;
    let exists = deps.get(c"persistedSessionExists")?;
    let id = if callable(exists)? && exists.call(deps, &[text(f, ID)?])?.truthy()? {
        text(f, ID)?
    } else {
        null(f)?
    };
    send(
        f.get(c"res")?,
        None,
        fields(
            f,
            &[
                ("ok", flag(f, true)?),
                ("enabled", flag(f, value.optional(c"enabled")?.truthy()?)?),
                ("needsLogin", flag(f, needs)?),
                ("lastOutcome", or(outcome, null(f)?)?),
                (
                    "consecutiveFailures",
                    or(value.optional(c"consecutiveFailures")?, num(f, 0.)?)?,
                ),
                ("loginSessionId", id),
                (
                    "loginCommand",
                    if needs {
                        text(f, "claude auth login")?
                    } else {
                        null(f)?
                    },
                ),
            ],
        )?,
    )?;
    undef(f)
}
fn opened(f: L<'_>) -> Result<L<'_>> {
    let r = f.get(c"result")?;
    send(
        f.get(c"res")?,
        None,
        fields(
            f,
            &[
                ("ok", flag(f, true)?),
                ("sessionId", r.get(c"sessionId")?),
                ("reused", flag(f, r.get(c"reused")?.truthy()?)?),
                (
                    "hint",
                    text(
                        f,
                        "在打开的终端里完成 Claude 登录，登录成功后该终端会自动关闭",
                    )?,
                ),
            ],
        )?,
    )
}
fn mount<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let app = args[0];
    let deps = args[1];
    if !callable(app.optional(c"get")?)? || !callable(app.optional(c"post")?)? {
        return Err(ports.type_error("[claude-oauth] Express-compatible app is required"));
    }
    if !callable(deps.optional(c"getStatus")?)? {
        return Err(ports.type_error("[claude-oauth] getStatus is required"));
    }
    let open_login = deps.get(c"openLoginSession")?;
    let open_login = if callable(open_login)? {
        open_login
    } else {
        open(ports, &mut [deps])?
    };
    let read = callable_default(
        deps.get(c"readCredentialExpiry")?,
        function(ports, "readExpiry", 0, 0, |p, _| resolved(null(p)?))?,
    )?;
    let state = fields(
        ports,
        &[("deps", deps), ("open", open_login), ("read", read)],
    )?;
    call(
        app,
        c"get",
        &[
            text(app, "/api/claude/oauth/status")?,
            function(state, "claudeStatus", 2, 2, |s, a| {
                async_result(s, || {
                    let f = copy(s, &[("res", a[1])])?;
                    let closer = s.get(c"deps")?.get(c"closer")?;
                    if closer.truthy()? {
                        then(
                            call(closer, c"maybeClose", &[text(s, "status-poll")?])?,
                            f,
                            |f, _| status(f),
                        )
                    } else {
                        status(f)
                    }
                })
            })?,
        ],
    )?;
    call(
        app,
        c"post",
        &[
            text(app, "/api/claude/oauth/login")?,
            function(state, "claudeLogin", 2, 2, |s, a| {
                let res = a[1];
                let f = copy(s, &[("res", res)])?;
                let result = async_result(s, || s.get(c"open")?.call_plain(&[]))?;
                let outcome = then(result, f, |f, a| {
                    if !a[0].optional(c"ok")?.truthy()? {
                        return send(
                            f.get(c"res")?,
                            Some(500),
                            fields(
                                f,
                                &[
                                    ("ok", flag(f, false)?),
                                    (
                                        "error",
                                        or(
                                            a[0].optional(c"error")?,
                                            text(f, "login session unavailable")?,
                                        )?,
                                    ),
                                ],
                            )?,
                        );
                    }
                    f.set(c"result", a[0])?;
                    let closer = f.get(c"deps")?.get(c"closer")?;
                    if !closer.truthy()? {
                        return opened(f);
                    }
                    f.set(c"closer", closer)?;
                    then(f.get(c"read")?.call_plain(&[])?, f, |f, a| {
                        call(f.get(c"closer")?, c"noteOpened", &[a[0]])?;
                        opened(f)
                    })
                })?;
                recover(outcome, res, |res, a| {
                    send(
                        res,
                        Some(500),
                        fields(
                            res,
                            &[("ok", flag(res, false)?), ("error", a[0].get(c"message")?)],
                        )?,
                    )
                })
            })?,
        ],
    )?;
    undef(ports)
}

fn surface<'a>(ports: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = args[0];
    let closer = closer(ports, &mut [deps])?;
    let state = fields(
        ports,
        &[("ports", ports), ("deps", deps), ("closer", closer)],
    )?;
    let api = methods(
        state,
        &[
            ("afterRefresh", 1, |f, a| {
                call(
                    f.get(c"closer")?,
                    c"maybeClose",
                    &[or(a[0], text(f, "periodic")?)?],
                )
            }),
            ("mountRoutes", 1, |f, a| {
                let deps = f.get(c"deps")?;
                let opts = pick(
                    deps,
                    &[
                        c"directories",
                        c"createSessionRecord",
                        c"disposeLoginTerminal",
                    ],
                )?;
                opts.set(c"closer", f.get(c"closer")?)?;
                opts.set(
                    c"getStatus",
                    function(deps, "getStatus", 0, 0, |d, _| {
                        call(d.get(c"refresher")?, c"status", &[])
                    })?,
                )?;
                opts.set(
                    c"persistedSessionExists",
                    function(deps, "hasSession", 1, 1, |d, a| {
                        call(d.get(c"persistedSessions")?, c"has", a)
                    })?,
                )?;
                opts.set(
                    c"readCredentialExpiry",
                    function(deps, "readCredentialExpiry", 0, 0, |d, _| {
                        async_result(d, || {
                            then(
                                call(d.get(c"refresher")?, c"readCredentials", &[])?,
                                d,
                                |d, a| {
                                    if a[0].get(c"ok")?.truthy()? {
                                        a[0].get(c"expiresAt")
                                    } else {
                                        null(d)
                                    }
                                },
                            )
                        })
                    })?,
                )?;
                mount(root(f)?, &mut [a[0], opts])
            }),
        ],
    )?;
    let out = fields(ports, &[("closer", closer)])?;
    out.spread_from(api)?;
    out.freeze()
}

#[napi]
pub fn claude_oauth_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("mountClaudeOAuthRoutes", 2, mount),
            ("createLoginSessionOpener", 1, open),
            ("createLoginSessionCloser", 1, closer),
            ("createClaudeOAuthSurface", 1, surface),
        ],
    )?;
    api.set(c"CLAUDE_AUTH_SESSION_ID", text(p, ID)?)?;
    Ok(api.raw())
}
