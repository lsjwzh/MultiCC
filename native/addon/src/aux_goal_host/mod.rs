//! Goal prechecks and auxiliary HTTP work share a priority queue with one
//! serial lane and independent keyed slots for concurrent session work.
mod catalog;
mod goal;
mod health;
mod queue;
mod slot;
use crate::event_push_ports::util::*;
use napi_derive::napi;
const AUX: &str = "__aux__";
fn q(o: L<'_>) -> Result<L<'_>> {
    o.get(c"queue")
}
fn d(o: L<'_>) -> Result<L<'_>> {
    o.get(c"deps")
}
fn concurrency(env: L<'_>) -> Result<L<'_>> {
    let mut value = env.optional(c"MULTICC_AUX_CONCURRENCY")?;
    if value.nullish()? {
        value = env.optional(c"AUX_CONCURRENCY")?
    }
    goal::clamp(value, 1., 16., 5.)
}
fn protocol(v: L<'_>) -> Result<L<'_>> {
    let value = call(string(or(v, text(v, "")?)?)?, c"toLowerCase", &[])?;
    text(
        v,
        if value.is_string("openai")? {
            "openai"
        } else {
            "anthropic"
        },
    )
}
fn safe<'a>(p: L<'a>, e: L<'a>, fallback: L<'a>) -> Result<L<'a>> {
    let message = if e.truthy()? && object(e)? {
        e.get(c"message")?
    } else {
        e
    };
    p.get(c"sanitize")?.call_plain(&[message, fallback])
}
fn save_aux(o: L<'_>) -> Result<()> {
    let deps = d(o)?;
    o.catch(|| {
        deps.get(c"atomicWriteJson")?
            .call_plain(&[deps.get(c"auxConfigFile")?, o.get(c"config")?])
    })?;
    Ok(())
}
fn read_config<'a>(deps: L<'a>, k: &std::ffi::CStr) -> Result<L<'a>> {
    parse(call(
        deps.get(c"fs")?,
        c"readFileSync",
        &[deps.get(k)?, text(deps, "utf8")?],
    )?)
}
fn init<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = d(o)?;
    o.catch(|| {
        let old = read_config(deps, c"auxConfigFile")?;
        let model = old.get(c"model")?;
        let m = if model.truthy()? {
            or(call(string(model)?, c"trim", &[])?, null(o)?)?
        } else {
            null(o)?
        };
        let proto = or(
            old.get(c"protocol")?,
            text(
                o,
                if old.get(c"cli")?.is_string("codex")? {
                    "openai"
                } else {
                    "anthropic"
                },
            )?,
        )?;
        o.set(
            c"config",
            fields(
                o,
                &[
                    ("protocol", protocol(proto)?),
                    ("providerId", or(old.get(c"providerId")?, null(o)?)?),
                    ("model", m),
                ],
            )?,
        )?;
        save_aux(o)?;
        undef(o)
    })?;
    let sessions = deps.get(c"persistedSessions")?;
    let id = text(o, AUX)?;
    let save = if !has(sessions, id)? {
        put(
            sessions,
            id,
            fields(
                o,
                &[
                    ("id", id),
                    ("cwd", deps.get(c"rootDir")?),
                    ("createdAt", o.global()?.get(c"Date")?.construct(&[])?),
                    ("type", text(o, "aux")?),
                    ("label", text(o, "AI Assistant")?),
                ],
            )?,
        )?;
        Some("startup.aux-session-create")
    } else {
        let record = get(sessions, id)?;
        if !record.get(c"type")?.is_string("aux")? {
            record.set(c"type", text(o, "aux")?)?;
            record.set(c"label", text(o, "AI Assistant")?)?;
            Some("startup.aux-session-repair")
        } else {
            None
        }
    };
    if let Some(s) = save {
        deps.get(c"savePersistedSessionsBestEffort")?
            .call_plain(&[text(o, s)?])?;
    }
    call(
        o.get(c"logger")?,
        c"log",
        &[cat(
            o,
            &[
                text(o, "[multicc/aux] AuxQueue initialized (direct HTTP, pool=")?,
                q(o)?.get(c"concurrency")?,
                text(o, " + serial lane=1)")?,
            ],
        )?],
    )?;
    undef(o)
}
fn target<'a>(o: L<'a>, protocol: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let deps = d(o)?;
    let cfg = fields(
        o,
        &[
            ("port", deps.get(c"getPort")?.call_plain(&[])?),
            (
                "claudeOfficialViaProxy",
                deps.get(c"getClaudeOfficialViaProxy")?.call_plain(&[])?,
            ),
        ],
    )?;
    call(
        deps.get(c"providers")?,
        c"resolveAuxHttpTarget",
        &[protocol, id, cfg],
    )
}
fn resolve_target<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let c = o.get(c"config")?;
    let candidate = target(o, c.get(c"protocol")?, c.get(c"providerId")?)?;
    if !candidate.get(c"available")?.truthy()? {
        let reason = safe(
            root(o)?,
            candidate.get(c"reason")?,
            text(o, "缺少可调用的 HTTP 端点")?,
        )?;
        let msg = cat(o, &[text(o, "Aux Provider 不可用：")?, reason])?;
        return Err(o.global()?.get(c"Error")?.construct(&[msg])?.throw_error());
    }
    Ok(candidate)
}
fn enqueue_http<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[1];
    let b = or(a[0].get(c"body")?, obj(o)?)?;
    let prompt = b.get(c"prompt")?;
    if !prompt.truthy()? {
        return error(res, 400, "prompt required", false);
    }
    let raw = b.get(c"id")?;
    let mut id = if raw.kind()? == sys::ValueType::napi_string {
        call(raw, c"trim", &[])?
    } else {
        text(o, "")?
    };
    if length(id)? == 0 || length(id)? > 80 || !matches(id, "^[A-Za-z0-9_-]+$")? {
        id = call(d(o)?.get(c"crypto")?, c"randomUUID", &[])?
    }
    let task = fields(
        o,
        &[
            ("id", id),
            ("type", or(b.get(c"type")?, text(o, "manual")?)?),
            ("priority", text(o, "interactive")?),
            ("prompt", prompt),
            ("meta", or(b.get(c"meta")?, obj(o)?)?),
        ],
    )?;
    let ctx = fields(o, &[("ports", root(o)?), ("id", id), ("res", res)])?;
    let work = then(call(q(o)?, c"enqueue", &[task])?, ctx, |c, a| {
        send(
            c.get(c"res")?,
            None,
            fields(
                c,
                &[
                    ("ok", flag(c, true)?),
                    ("result", a[0].get(c"text")?),
                    ("taskId", c.get(c"id")?),
                ],
            )?,
        )
    })?;
    recover(work, ctx, |c, a| {
        let e = a[0];
        let why = if e.optional(c"cancelled")?.truthy()? {
            text(c, "cancelled")?
        } else {
            safe(root(c)?, e, text(c, "aux failed")?)?
        };
        send(
            c.get(c"res")?,
            None,
            fields(
                c,
                &[
                    ("ok", flag(c, false)?),
                    ("error", why),
                    ("taskId", c.get(c"id")?),
                ],
            )?,
        )
    })?;
    undef(o)
}
fn save_goal<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let goal = goal::normalize(root(o)?, a[0].get(c"body")?)?;
    o.set(c"goal", goal)?;
    let deps = d(o)?;
    if let Err(e) = deps
        .get(c"atomicWriteJson")?
        .call_plain(&[deps.get(c"goalConfigFile")?, goal])
    {
        let cause = caught_value(o, e)?;
        let msg = safe(root(o)?, cause, text(o, "save failed")?)?;
        call(
            o.get(c"logger")?,
            c"warn",
            &[text(o, "[multicc/goal] save config failed:")?, msg],
        )?;
    }
    send(
        a[1],
        None,
        merged(o, &[fields(o, &[("ok", flag(o, true)?)])?, goal])?,
    )?;
    undef(o)
}
fn mount<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let deps = a[1];
    let env = with_default(deps.get(c"env")?, p.get(c"env")?)?;
    let timeout = env.global()?.get(c"parseInt")?.call_plain(&[
        or(env.get(c"AUX_TIMEOUT_MS")?, text(p, "90000")?)?,
        num(p, 10.)?,
    ])?;
    let config = fields(
        p,
        &[
            ("protocol", text(p, "anthropic")?),
            ("providerId", null(p)?),
            ("model", null(p)?),
        ],
    )?;
    let o = fields(
        p,
        &[
            ("ports", p),
            ("deps", deps),
            ("env", env),
            (
                "timeout",
                num(p, or(timeout, num(p, 90000.)?)?.number()?.max(10000.))?,
            ),
            ("config", config),
            (
                "logger",
                with_default(deps.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            (
                "now",
                with_default(deps.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
        ],
    )?;
    let queue = queue::build(o)?;
    let goal = match o.catch(|| goal::normalize(p, read_config(deps, c"goalConfigFile")?))? {
        Some(v) => v,
        None => goal::normalize(p, null(p)?)?,
    };
    o.set(c"goal", goal)?;
    let routes: [(&std::ffi::CStr, &str, Action); 10] = [
        (c"get", "/api/aux/status", |o, a| {
            send(a[1], None, call(q(o)?, c"getStatus", &[])?)?;
            undef(o)
        }),
        (c"get", "/api/aux/health", |o, a| {
            send(
                a[1],
                None,
                fields(o, &[("health", spread(q(o)?.get(c"health")?)?)])?,
            )?;
            undef(o)
        }),
        (c"get", "/api/aux/history", |o, a| {
            let n = o
                .global()?
                .get(c"parseInt")?
                .call_plain(&[a[0].get(c"query")?.get(c"limit")?])?;
            let n = or(n, num(o, 50.)?)?.number()?.min(200.);
            let deps = d(o)?;
            let view = with_default(deps.get(c"viewChatHistory")?, deps.get(c"loadChatHistory")?)?;
            send(
                a[1],
                None,
                slice(view.call_plain(&[text(o, AUX)?])?, -n, None)?,
            )?;
            undef(o)
        }),
        (c"post", "/api/aux/enqueue", enqueue_http),
        (c"post", "/api/aux/cancel", |o, a| {
            let id = a[0].get(c"body")?.optional(c"id")?;
            if !id.truthy()? {
                return error(a[1], 400, "id required", true);
            }
            call(q(o)?, c"cancel", &[string(id)?])?;
            send(a[1], None, fields(o, &[("ok", flag(o, true)?)])?)
        }),
        (c"get", "/api/aux/config", catalog::get_config),
        (c"post", "/api/aux/config", catalog::set_config),
        (c"get", "/api/settings/goal", |o, a| {
            send(
                a[1],
                None,
                copy(
                    o.get(c"goal")?,
                    &[
                        ("dimensionLabels", root(o)?.get(c"labels")?),
                        ("precheckWaitMs", num(o, goal::wait_ms(o)?)?),
                    ],
                )?,
            )?;
            undef(o)
        }),
        (c"post", "/api/settings/goal", save_goal),
        (c"post", "/api/goal/precheck", goal::precheck),
    ];
    for (verb, path, f) in routes {
        call(
            app,
            verb,
            &[text(o, path)?, function(o, "auxRoute", 2, 2, f)?],
        )?;
    }
    let api = fields(
        o,
        &[
            ("AUX_SESSION_ID", text(o, AUX)?),
            ("AUX_HISTORY_MAX", num(o, 200.)?),
            ("auxQueue", queue),
        ],
    )?;
    api.spread_from(methods(
        o,
        &[
            ("getAuxConfig", 0, |o, _| spread(o.get(c"config")?)),
            ("getAuxHealth", 0, |o, _| {
                call(q(o)?, c"getStatus", &[])?.get(c"health")
            }),
            ("clearAuxProvider", 1, |o, a| {
                let cfg = o.get(c"config")?;
                if !a[0].truthy()? || !cfg.get(c"providerId")?.equals(a[0])? {
                    return flag(o, false);
                }
                cfg.set(c"providerId", null(o)?)?;
                save_aux(o)?;
                flag(o, true)
            }),
        ],
    )?)?;
    Ok(api)
}
#[napi]
pub fn aux_goal_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let serial = p
        .global()?
        .get(c"Set")?
        .construct(&[strings(p, &["memory_distill", "memory_review"])?])?;
    p.set(c"serialTypes", serial)?;
    let api = defaulted_methods(
        p,
        &[
            ("resolveAuxConcurrency", 1, 1, |_, a| concurrency(a[0])),
            ("auxLaneOf", 1, 1, |p, a| queue::lane(p, a[0])),
            ("auxSerialKeyOf", 1, 1, |p, a| queue::key(p, a[0])),
            ("normalizeAuxProtocol", 1, 1, |_, a| protocol(a[0])),
            ("normalizeGoalConfig", 1, 1, |p, a| goal::normalize(p, a[0])),
            ("buildGoalPrecheckPrompt", 2, 2, |p, a| {
                goal::prompt(p, a[0], a[1])
            }),
            ("parseGoalVerdict", 1, 1, |_, a| goal::verdict(a[0])),
            ("safeAuxErrorMessage", 1, 2, |p, a| {
                safe(p, a[0], with_default(a[1], text(p, "aux failed")?)?)
            }),
            ("mountAuxGoalRoutes", 2, 2, mount),
        ],
    )?;
    api.set(c"AUX_SESSION_ID", text(p, AUX)?)?;
    api.set(c"AUX_HISTORY_MAX", num(p, 200.)?)?;
    api.set(c"AUX_CONCURRENCY_DEFAULT", num(p, 5.)?)?;
    api.set(c"AUX_CONCURRENCY_MAX", num(p, 16.)?)?;
    api.set(c"AUX_SERIAL_TYPES", serial)?;
    api.set(c"GOAL_DIMENSIONS", p.get(c"labels")?)?;
    Ok(api.raw())
}
