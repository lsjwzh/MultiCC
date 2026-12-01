//! Session workspace lifecycle. Only the Promise lease, local path APIs and
//! startup progress iterator are injected by the V8 host.
mod composition;
mod policy;
mod startup;
mod sweep;
mod transitions;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use policy::*;
use std::ffi::CStr;

fn yes(v: L<'_>, k: &CStr) -> Result<bool> {
    v.optional(k)?.truthy()
}
fn result<'a>(p: L<'a>, ok: bool, extra: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = fields(p, &[("ok", flag(p, ok)?)])?;
    for (k, v) in extra {
        out.set_key(text(p, k)?, *v)?
    }
    Ok(out)
}
fn code<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    result(p, false, &[("code", text(p, name)?)])
}
fn coded<'a>(p: L<'a>, msg: &str, code: L<'a>) -> Result<napi::Error> {
    let e = error_value(p, msg)?;
    e.set(c"code", code)?;
    Ok(e.throw_error())
}
fn ctx<'a>(p: L<'a>, id: L<'a>, o: L<'a>) -> Result<L<'a>> {
    fields(p, &[("p", p), ("id", id), ("opts", o)])
}
fn record(c: L<'_>) -> Result<L<'_>> {
    get(c.get(c"p")?.get(c"records")?, c.get(c"id")?)
}
fn opts(c: L<'_>) -> Result<L<'_>> {
    c.get(c"opts")
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    timestamp(now(p)?)
}
fn publish(p: L<'_>, action: &str, status: &str, id: L<'_>, code: L<'_>) -> Result<()> {
    let e = fields(
        p,
        &[
            ("type", text(p, "session_workspace")?),
            ("action", text(p, action)?),
            ("status", text(p, status)?),
            ("sessionId", id),
            ("code", code),
        ],
    )?
    .freeze()?;
    p.catch(|| p.get(c"onEvent")?.call_plain(&[e]))?;
    p.catch(|| {
        p.get(c"metric")?.call_plain(&[
            text(p, &format!("session_hibernation_{action}_{status}"))?,
            num(p, 1.)?,
        ])
    })?;
    Ok(())
}
fn event(c: L<'_>, action: &str, status: &str, code: L<'_>) -> Result<()> {
    publish(c.get(c"p")?, action, status, c.get(c"id")?, code)
}
type Update = for<'a> fn(L<'a>, L<'a>) -> Result<()>;
fn persist(c: L<'_>, source: &str, update: Update) -> Result<()> {
    let p = c.get(c"p")?;
    let mutate = function(c, "updateWorkspace", 1, 1, move |c, args| {
        let r = get(args[0], c.get(c"id")?)?;
        if !r.truthy()? {
            return null(c);
        }
        update(c, r)?;
        r.assign(c"workspaceStateUpdatedAt", clock(c.get(c"p")?)?)?;
        Ok(r)
    })?;
    call(
        p.get(c"persistence")?,
        c"mutate",
        &[text(c, source)?, mutate],
    )?;
    Ok(())
}
fn touch(c: L<'_>, source: &str) -> Result<()> {
    persist(c, source, |c, r| {
        r.assign(c"lastWorkAt", clock(c.get(c"p")?)?)?;
        let e = r.get(c"workspaceStateErrorCode")?;
        if !e.is_string("workspace_branch_mismatch")?
            && !e.is_string("workspace_worktree_unregistered")?
            && (e.nullish()? || !call(e, c"startsWith", &[text(c, "wake_sync_")?])?.truthy()?)
        {
            r.assign(c"workspaceStateErrorCode", null(c)?)?
        }
        Ok(())
    })
}
fn serialized<'a>(c: L<'a>, key: L<'a>, action: Action) -> Result<L<'a>> {
    call(
        c.get(c"p")?.get(c"coord")?,
        c"serialized",
        &[key, function(c, "run", 0, 0, action)?],
    )
}
fn inspect<'a>(c: L<'a>, r: L<'a>) -> Result<L<'a>> {
    async_result(c, || {
        let p = c.get(c"p")?;
        let dir = get(p.get(c"directories")?, r.get(c"dirId")?)?;
        if !dir.truthy()? {
            return fields(
                c,
                &[
                    ("pathExists", p.get(c"pathExists")?.call_plain(&[r])?),
                    ("branchExists", flag(c, false)?),
                    ("valid", flag(c, false)?),
                    ("code", text(c, "directory_missing")?),
                ],
            );
        }
        then(call(p.get(c"git")?, c"inspect", &[dir, r])?, c, |c, a| {
            if object(a[0])? {
                Ok(a[0])
            } else {
                obj(c)
            }
        })
    })
}
fn session_c<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    ctx(
        p,
        a[0],
        if a.len() > 1 {
            default_object(a[1])?
        } else {
            obj(p)?
        },
    )
}
fn locked_op<'a>(p: L<'a>, a: &[L<'a>], action: Action) -> Result<L<'a>> {
    let c = session_c(p, a)?;
    serialized(c, a[0], action)
}
fn runtime<'a>(ports: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("coord", call(ports, c"coordination", &[])?),
            ("stopped", flag(ports, false)?),
            ("timer", null(ports)?),
        ],
    )?;
    for key in [c"records", c"directories"] {
        let v = o.get(key)?;
        if !object(v)? || !v.instance_of(p.global()?.get(c"Map")?)? {
            return Err(p.type_error("hibernation requires record and directory maps"));
        }
        p.set(key, v)?;
    }
    let persistence = o.get(c"persistence")?;
    if !callable(persistence.optional(c"mutate")?)? {
        return Err(p.type_error("hibernation requires required persistence"));
    }
    let git = o.get(c"git")?;
    for (name, key) in [
        ("inspect", c"inspect"),
        ("detach", c"detach"),
        ("thaw", c"thaw"),
    ] {
        if !callable(git.optional(key)?)? {
            return Err(p.type_error(&format!("hibernation git.{name} port is required")));
        }
    }
    p.set(c"persistence", persistence)?;
    p.set(c"git", git)?;
    for (k, default) in [
        (c"loadHistory", ports.get(c"empty")?),
        (c"inspectBlockers", ports.get(c"empty")?),
        (c"closePersistent", ports.get(c"close")?),
        (c"updateChatCwd", ports.get(c"noop")?),
        (c"pathExists", ports.get(c"pathExists")?),
        (c"onEvent", ports.get(c"noop")?),
        (c"metric", ports.get(c"noop")?),
        (c"logger", p.global()?.get(c"console")?),
        (c"now", p.global()?.get(c"Date")?.get(c"now")?),
        (c"setTimeoutFn", p.global()?.get(c"setTimeout")?),
        (c"clearTimeoutFn", p.global()?.get(c"clearTimeout")?),
    ] {
        p.set(k, with_default(o.get(k)?, default)?)?
    }
    for (k, default) in [
        (c"idleMs", IDLE),
        (c"intervalMs", INTERVAL),
        (c"startupDelayMs", DELAY),
        (c"awakeLimit", LIMIT),
    ] {
        let v = option_num(o.get(k)?, default)?;
        p.set(
            k,
            num(
                p,
                if k == c"awakeLimit" {
                    v.clamp(0., 1024.)
                } else {
                    v
                },
            )?,
        )?
    }
    let batch = o.get(c"batchSize")?.explicit_number()?;
    p.set(
        c"batchSize",
        num(
            p,
            (if batch == 0. || batch.is_nan() {
                BATCH
            } else {
                batch
            })
            .clamp(1., 64.),
        )?,
    )?;
    let reclaimer = fields(
        p,
        &[
            ("records", p.get(c"records")?),
            ("now", p.get(c"now")?),
            ("idleMs", p.get(c"idleMs")?),
            ("batchSize", p.get(c"batchSize")?),
            (
                "eligible",
                function(p, "eligible", 1, 2, |p, a| {
                    eligibility(p, a[0], default_object(a[1])?)
                })?,
            ),
            (
                "hibernate",
                function(p, "hibernate", 2, 2, |p, a| {
                    locked_op(p, a, transitions::hibernate)
                })?,
            ),
            (
                "publish",
                function(p, "publish", 3, 4, |p, a| {
                    publish(p, &s(a[0])?, &s(a[1])?, a[2], with_default(a[3], null(p)?)?)?;
                    undef(p)
                })?,
            ),
            (
                "isStopped",
                function(p, "isStopped", 0, 0, |p, _| p.get(c"stopped"))?,
            ),
        ],
    )?;
    let reclaimer = call(
        ports.get(c"native")?,
        c"sessionHibernationReclaimerCreate",
        &[reclaimer],
    )?;
    p.set(c"reclaimer", reclaimer)?;
    let api = defaulted_methods(
        p,
        &[
            ("ensureAwake", 1, 1, |p, a| {
                locked_op(p, a, transitions::wake)
            }),
            ("hibernate", 2, 2, |p, a| {
                locked_op(p, a, transitions::hibernate)
            }),
            ("reclaimMergedWorkspace", 3, 4, transitions::merged),
            ("admit", 2, 2, transitions::admit),
            ("acquireDelivery", 1, 1, transitions::delivery),
            ("touchTerminal", 1, 2, |p, a| {
                let c = session_c(p, a)?;
                if yes(opts(c)?, c"interim")?
                    || yes(opts(c)?, c"_interim")?
                    || !yes(record(c)?, c"taskBoundTaskId")?
                {
                    return resolved(flag(p, false)?);
                }
                serialized(c, a[0], |c, _| {
                    touch(c, "runtime.hibernate.terminal")?;
                    flag(c, true)
                })
            }),
            ("assertAwake", 1, 1, |p, a| {
                let r = get(p.get(c"records")?, a[0])?;
                if !r.truthy()? {
                    return Err(coded(
                        p,
                        "session not found",
                        text(p, "SESSION_NOT_FOUND")?,
                    )?);
                }
                if state(r)? != "awake" || !p.get(c"pathExists")?.call_plain(&[r])?.truthy()? {
                    return Err(coded(
                        p,
                        "session workspace is hibernated",
                        text(p, "SESSION_HIBERNATED")?,
                    )?);
                }
                flag(p, true)
            }),
            ("isLocked", 1, 1, |p, a| {
                call(p.get(c"coord")?, c"isLocked", &[a[0]])
            }),
            ("enforceAwakeBudget", 0, 0, |p, _| sweep::budget(p)),
            ("sweep", 0, 0, |p, _| sweep::sweep(p)),
            ("reclaim", 0, 1, sweep::reclaim),
            ("reconcileStartup", 1, 1, |p, a| {
                async_result(p, || startup::reconcile(p, a[0]))
            }),
            ("start", 0, 0, |p, _| sweep::start(p)),
            ("stop", 0, 0, |p, _| sweep::stop(p)),
            ("status", 0, 0, |p, _| {
                fields(
                    p,
                    &[
                        ("stopped", p.get(c"stopped")?),
                        ("scheduled", flag(p, yes(p, c"timer")?)?),
                        ("sweeping", call(p.get(c"coord")?, c"sweeping", &[])?),
                        ("awakeLimit", p.get(c"awakeLimit")?),
                        ("idleMs", p.get(c"idleMs")?),
                        (
                            "capacityReclaims",
                            call(p.get(c"reclaimer")?, c"pendingCapacity", &[])?,
                        ),
                        ("activeOperations", call(p.get(c"coord")?, c"active", &[])?),
                    ],
                )?
                .freeze()
            }),
            ("policy", 0, 0, |p, _| {
                let out = pick(
                    p,
                    &[c"idleMs", c"intervalMs", c"startupDelayMs", c"batchSize"],
                )?;
                out.set(
                    c"enabled",
                    flag(
                        p,
                        p.get(c"idleMs")?.positive()? && p.get(c"intervalMs")?.positive()?,
                    )?,
                )?;
                out.freeze()
            }),
        ],
    )?;
    api.set(c"reclaimForCapacity", reclaimer.get(c"reclaimForCapacity")?)?;
    api.freeze()
}
#[napi]
pub fn session_hibernation_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createSessionHibernation", 1, 1, |p, a| {
                composition::create(p, a[0])
            }),
            ("createSessionHibernationRuntime", 0, 1, |p, a| {
                runtime(p, default_object(a[0])?)
            }),
            ("evaluateSessionEligibility", 1, 2, |p, a| {
                eligibility(p, a[0], default_object(a[1])?)
            }),
            ("inferLastWorkAt", 0, 2, |p, a| {
                inferred(p, default_object(a[0])?, a[1])
            }),
            ("resolveSessionCwd", 1, 2, |p, a| {
                cwd(p, a[0], default_object(a[1])?)
            }),
            ("initializeSessionWorktrees", 0, 1, |p, a| {
                async_result(p, || startup::init(p, default_object(a[0])?))
            }),
        ],
    )?;
    for (k, n) in [
        (c"DEFAULT_DURABLE_STALE_MS", composition::DURABLE_STALE),
        (c"DEFAULT_AWAKE_LIMIT", LIMIT),
        (c"DEFAULT_HIBERNATE_BATCH_SIZE", BATCH),
        (c"DEFAULT_HIBERNATE_IDLE_MS", IDLE),
        (c"DEFAULT_HIBERNATE_INTERVAL_MS", INTERVAL),
        (c"DEFAULT_HIBERNATE_STARTUP_DELAY_MS", DELAY),
    ] {
        api.set(k, num(p, n)?)?
    }
    api.set(
        c"WORKSPACE_STATES",
        p.global()?.get(c"Set")?.construct(&[strings(p, STATES)?])?,
    )?;
    Ok(api.raw())
}
