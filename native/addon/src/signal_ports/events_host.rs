//! Internal event port, with durable mutation before resource reconciliation.
use super::util::*;
const PATH: &str = "/api/__host/events";
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(
        p,
        &[
            ("createEventsRuntime", 0, 1, create),
            ("mountEventsHostRoute", 1, 2, |p, a| {
                call(create(p, &mut [a[1]])?, c"mount", &[a[0]])?;
                undef(p)
            }),
        ],
    )?;
    out.set(c"HOST_PATH", text(p, PATH)?)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let p = fields(
        p,
        &[
            ("ports", root(p)?),
            ("deps", d),
            (
                "logger",
                or(d.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            (
                "now",
                callable_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "uuid",
                or(
                    d.get(c"randomUUID")?,
                    root(p)?.get(c"crypto")?.get(c"randomUUID")?,
                )?,
            ),
            (
                "annotation",
                if d.get(c"annotation")?.truthy()? {
                    d.get(c"annotation")?
                } else {
                    super::annotation::get_api(p)?
                },
            ),
            (
                "check",
                callable_default(
                    d.get(c"checkChannelTarget")?,
                    function(p, "", 2, 2, |p, a| call(registry(p)?, c"checkTarget", a))?,
                )?,
            ),
            (
                "unknown",
                p.global()?
                    .get(c"Symbol")?
                    .call_plain(&[text(p, "unknown")?])?,
            ),
        ],
    )?;
    methods(
        p,
        &[
            ("handle", 1, |p, a| {
                async_result(p, || invoke(p, as_object(a[0])?))
            }),
            ("mount", 1, mount),
        ],
    )
}
fn identity(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("id", p.get(c"uuid")?.call_plain(&[])?),
            ("createdAt", iso(now(p)?)?),
        ],
    )
}
fn invoke<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let d = p.get(c"deps")?;
    match s(b.get(c"op")?)?.as_str() {
        "identity" => identity(p),
        "rules-state" => {
            let out = fields(
                p,
                &[(
                    "count",
                    call(d.get(c"engine")?, c"listGlobal", &[])?.get(c"length")?,
                )],
            )?;
            out.spread_from(identity(p)?)?;
            Ok(out)
        }
        "rules-list" => call(d.get(c"engine")?, c"listGlobal", &[]),
        "rules-add" => {
            let rule = as_object(b.get(c"rule")?)?;
            call(d.get(c"engine")?, c"insertGlobal", &[rule])?;
            fields(p, &[("rule", rule)])
        }
        "rules-get" => {
            let rule = call(d.get(c"engine")?, c"findGlobal", &[str0(b.get(c"id")?)?])?;
            fields(
                p,
                &[
                    ("found", flag(p, rule.truthy()?)?),
                    ("rule", if rule.truthy()? { rule } else { null(p)? }),
                ],
            )
        }
        "rules-replace" => fields(
            p,
            &[(
                "found",
                flag(
                    p,
                    call(
                        d.get(c"engine")?,
                        c"replaceGlobal",
                        &[str0(b.get(c"id")?)?, as_object(b.get(c"rule")?)?],
                    )?
                    .truthy()?,
                )?,
            )],
        ),
        "rules-remove" => fields(
            p,
            &[(
                "removed",
                call(d.get(c"engine")?, c"removeGlobal", &[str0(b.get(c"id")?)?])?,
            )],
        ),
        "check-channels" => {
            let rule = as_object(b.get(c"rule")?)?;
            let actions = array(p)?;
            let action = rule.get(c"action")?;
            if action.truthy()? && eq(action.get(c"kind")?, "channel")? {
                push(actions, action)?;
            }
            let steps = rule.get(c"then")?;
            if steps.is_array()? {
                for i in 0..length(steps)? {
                    let a = steps.element(i)?;
                    if a.truthy()? && eq(a.get(c"kind")?, "channel")? {
                        push(actions, a)?;
                    }
                }
            }
            for i in 0..length(actions)? {
                let a = actions.element(i)?;
                let problem = p
                    .get(c"check")?
                    .call_plain(&[a.get(c"plugin")?, a.get(c"target")?])?;
                if problem.truthy()? {
                    return fields(p, &[("problem", problem)]);
                }
            }
            fields(p, &[("problem", null(p)?)])
        }
        "cron-validate" => fields(
            p,
            &[(
                "valid",
                call(
                    d.get(c"cron")?,
                    c"validate",
                    &[string(coalesce(b.get(c"expression")?, text(p, "")?)?)?],
                )?,
            )],
        ),
        "recent" => fields(
            p,
            &[
                (
                    "events",
                    call(d.get(c"hub")?, c"recent", &[b.get(c"limit")?])?,
                ),
                ("runs", call(d.get(c"engine")?, c"recentResults", &[])?),
                ("chains", call(d.get(c"engine")?, c"pendingChains", &[])?),
            ],
        ),
        "list-all" => call(d.get(c"engine")?, c"listAll", &[]),
        "emit" => {
            let input = as_object(b.get(c"event")?)?;
            let event = call(
                d.get(c"hub")?,
                c"emit",
                &[
                    input.get(c"type")?,
                    coalesce(input.get(c"sessionId")?, null(p)?)?,
                    pick(input, &[c"goal", c"goalState"])?,
                    fields(p, &[("origin", text(p, "manual-test")?)])?,
                ],
            )?;
            fields(
                p,
                &[(
                    "eventId",
                    if event.truthy()? {
                        event.get(c"eventId")?
                    } else {
                        event
                    },
                )],
            )
        }
        "trigger-add" | "trigger-replace" | "trigger-delete" | "trigger-test" => trigger(p, b),
        "annotation-get" => {
            let a = p.get(c"annotation")?;
            fields(
                p,
                &[
                    ("config", a.get(c"CONFIG")?),
                    ("targets", call(a, c"loadTargets", &[])?),
                ],
            )
        }
        "annotation-relay" => call(
            p.get(c"annotation")?,
            c"relay",
            &[as_object(b.get(c"payload")?)?],
        ),
        _ => p.get(c"unknown"),
    }
}
fn trigger<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let d = p.get(c"deps")?;
    let op = s(b.get(c"op")?)?;
    let session = get(d.get(c"persistedSessions")?, str0(b.get(c"id")?)?)?;
    if !session.truthy()? {
        return if op == "trigger-add" {
            fields(p, &[("missing", flag(p, true)?)])
        } else {
            fields(p, &[("error", text(p, "not found")?)])
        };
    }
    if op == "trigger-test" {
        call(
            d.get(c"triggerRuntime")?,
            c"fireTrigger",
            &[
                session.get(c"id")?,
                as_object(b.get(c"trigger")?)?,
                text(p, "manual-test")?,
                fields(p, &[("persistence", text(p, "required")?)])?,
            ],
        )?;
    } else {
        let state = fields(p, &[("session", session), ("body", b)])?;
        let (source, mutation): (&str, Action) = if op == "trigger-add" {
            state.set(c"trigger", as_object(b.get(c"trigger")?)?)?;
            ("http.create-session-trigger", |p, _| {
                let session = p.get(c"session")?;
                if !session.get(c"triggers")?.is_array()? {
                    session.assign(c"triggers", array(p)?)?;
                }
                push(session.get(c"triggers")?, p.get(c"trigger")?)?;
                undef(p)
            })
        } else {
            let current = session.get(c"triggers")?;
            if !current.is_array()? {
                return fields(p, &[("error", text(p, "not found")?)]);
            }
            let id = str0(b.get(c"tid")?)?;
            let next = array(p)?;
            let mut found = None;
            for i in 0..length(current)? {
                let t = current.element(i)?;
                if t.get(c"id")?.equals(id)? {
                    if found.is_none() {
                        found = Some(i);
                    }
                } else {
                    push(next, t)?;
                }
            }
            let Some(index) = found else {
                return fields(p, &[("error", text(p, "trigger not found")?)]);
            };
            if op == "trigger-replace" {
                state.set(c"index", num(p, index as f64)?)?;
                state.set(c"trigger", as_object(b.get(c"trigger")?)?)?;
                ("http.update-session-trigger", |p, _| {
                    p.get(c"session")?
                        .get(c"triggers")?
                        .set_key(p.get(c"index")?, p.get(c"trigger")?)?;
                    undef(p)
                })
            } else {
                state.set(c"next", next)?;
                ("http.delete-session-trigger", |p, _| {
                    p.get(c"session")?.assign(c"triggers", p.get(c"next")?)?;
                    undef(p)
                })
            }
        };
        call(
            d.get(c"sessionPersistence")?,
            c"mutate",
            &[text(p, source)?, function(state, "", 0, 0, mutation)?],
        )?;
        call(
            d.get(c"triggerRuntime")?,
            c"reconcileSession",
            &[session.get(c"id")?],
        )?;
        if op == "trigger-add" {
            call(
                d,
                c"appendEvent",
                &[
                    session.get(c"dirId")?,
                    text(p, "trigger_added")?,
                    str0(b.get(c"label")?)?,
                    session.get(c"id")?,
                ],
            )?;
            return fields(p, &[("missing", flag(p, false)?)]);
        }
    }
    fields(p, &[("ok", flag(p, true)?)])
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    call(
        a[0],
        c"post",
        &[
            text(p, PATH)?,
            function(p, "", 2, 2, |p, a| {
                let is_local = callable_default(
                    p.get(c"deps")?.get(c"isLocal")?,
                    root(p)?.get(c"locality")?.get(c"isLocalRequest")?,
                )?;
                if !is_local.call_plain(&[a[0]])?.truthy()? {
                    return error(a[1], 404, "not found", false);
                }
                let state = copy(
                    p,
                    &[("res", a[1]), ("body", as_object(a[0].get(c"body")?)?)],
                )?;
                let promise = then(undef(p)?, state, |p, _| invoke(p, p.get(c"body")?))?;
                call(
                    promise,
                    c"then",
                    &[
                        function(state, "", 1, 1, |p, a| {
                            let res = p.get(c"res")?;
                            if a[0].equals(p.get(c"unknown")?)? {
                                return error(res, 400, "unknown host operation", false);
                            }
                            send(
                                res,
                                None,
                                fields(
                                    p,
                                    &[
                                        ("ok", flag(p, true)?),
                                        ("value", with_default(a[0], null(p)?)?),
                                    ],
                                )?,
                            )
                        })?,
                        function(state, "", 1, 1, |p, a| {
                            optional_call(
                                p.get(c"logger")?,
                                c"error",
                                &[
                                    text(p, "[events-host] operation failed")?,
                                    p.get(c"body")?.get(c"op")?,
                                    a[0],
                                ],
                            )?;
                            error(p.get(c"res")?, 500, "host operation failed", false)
                        })?,
                    ],
                )
            })?,
        ],
    )?;
    undef(p)
}
