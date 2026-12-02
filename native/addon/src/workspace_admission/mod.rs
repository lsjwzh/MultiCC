//! Admission owns the live permit identity, sequencing and release policy in Rust.
//! The host supplies existing repository/stream callbacks and Node IO primitives;
//! no source evaluation or JS policy fallback is used.
mod delivery;
mod employee_locks;
mod maintenance;
mod release;
mod separation;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn reg(p: L<'_>) -> Result<L<'_>> {
    p.get(c"registry")
}
fn store(p: L<'_>) -> Result<L<'_>> {
    p.get(c"store")
}
fn evidence(p: L<'_>) -> Result<L<'_>> {
    p.get(c"evidence")
}
fn active<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    get(p.get(c"active")?, id)
}
fn dc<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(deps(p)?, name, args)
}
fn optional<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let d = deps(p)?;
    let f = d.get(name)?;
    if f.nullish()? {
        undef(p)
    } else {
        f.call(d, args)
    }
}
fn rc<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(reg(p)?, name, args)
}
fn sc<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(store(p)?, name, args)
}
fn ec<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(evidence(p)?, name, args)
}
fn event(p: L<'_>, name: &str, pairs: &[(&str, L<'_>)]) -> Result<()> {
    dc(p, c"log", &[text(p, name)?, fields(p, pairs)?])?;
    Ok(())
}
fn failure<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    let e = error_value(p, code)?;
    e.set(c"code", text(p, code)?)?;
    e.set(c"status", num(p, 409.)?)?;
    e.set(
        c"backpressure",
        flag(
            p,
            matches!(code, "workspace_busy" | "workspace_lease_unavailable"),
        )?,
    )?;
    Ok(e)
}
fn fail(p: L<'_>, code: &str) -> Result<napi::Error> {
    Ok(failure(p, code)?.throw_error())
}
fn closed(p: L<'_>) -> Result<bool> {
    p.get(c"closed")?.truthy()
}
fn applicable(r: L<'_>) -> Result<bool> {
    Ok(r.optional(c"kind")?.is_string("chat")?
        && !in_strings(r.optional(c"type")?, &["aux", "gateway"])?
        && !r.get(c"taskExecutionSlot")?.truthy()?
        && !r.get(c"experimentalMode")?.truthy()?)
}
fn in_strings(v: L<'_>, names: &[&str]) -> Result<bool> {
    for n in names {
        if v.is_string(n)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn active_state(v: L<'_>) -> Result<bool> {
    in_strings(
        v,
        &[
            "reserved",
            "materializing",
            "starting",
            "running",
            "uncertain",
        ],
    )
}
fn record<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    get(deps(p)?.get(c"records")?, id)
}
fn records(p: L<'_>) -> Result<L<'_>> {
    list(call(deps(p)?.get(c"records")?, c"values", &[])?)
}
fn owner<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let seen = set(p)?;
    let mut r = record(p, id)?;
    while r.optional(c"workspaceOwnerSessionId")?.truthy()? {
        let id = r.get(c"id")?;
        if has(seen, id)? {
            return Err(fail(p, "workspace_owner_cycle")?);
        }
        call(seen, c"add", &[id])?;
        r = record(p, r.get(c"workspaceOwnerSessionId")?)?;
    }
    if !r.truthy()? {
        return Err(fail(p, "workspace_owner_missing")?);
    }
    Ok(r)
}
fn dir<'a>(p: L<'a>, r: L<'a>) -> Result<L<'a>> {
    get(deps(p)?.get(c"directories")?, r.get(c"dirId")?)
}
fn path<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(root(p)?.get(c"path")?, name, args)
}
fn exists<'a>(p: L<'a>, v: L<'a>) -> Result<bool> {
    call(root(p)?.get(c"fs")?, c"existsSync", &[v])?.truthy()
}
fn real<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(root(p)?.get(c"fs")?, c"realpathSync", &[v])
}
fn identify<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if !applicable(record(p, id)?)? {
        return null(p);
    }
    let r = owner(p, id)?;
    let d = dir(p, r)?;
    if !d.truthy()? {
        return Err(fail(p, "workspace_directory_missing")?);
    }
    let canonical = real(p, d.get(c"path")?)?;
    let declared = r.get(c"worktreePath")?;
    let declared = if declared.truthy()? {
        declared
    } else {
        path(
            p,
            c"join",
            &[
                canonical,
                or(
                    root(p)?.get(c"worktreeSubdir")?,
                    text(p, ".multicc-worktrees")?,
                )?,
                r.get(c"id")?,
            ],
        )?
    };
    let mut parent = path(p, c"resolve", &[declared])?;
    let mut tail = Vec::new();
    while !exists(p, parent)? {
        tail.push(path(p, c"basename", &[parent])?);
        let next = path(p, c"dirname", &[parent])?;
        if next.equals(parent)? {
            return Err(fail(p, "workspace_path_unresolved")?);
        }
        parent = next;
    }
    let mut parts = vec![real(p, parent)?];
    parts.extend(tail.into_iter().rev());
    let location = path(p, c"join", &parts)?;
    let planned = r.get(c"workspaceState")?.is_string("planned")?;
    let w = rc(
        p,
        c"register",
        &[fields(
            p,
            &[
                ("ownerId", r.get(c"id")?),
                ("dirId", d.get(c"id")?),
                ("path", location),
                (
                    "branch",
                    or(
                        r.get(c"branch")?,
                        cat(p, &[text(p, "multicc/")?, r.get(c"id")?])?,
                    )?,
                ),
                ("baseRef", d.get(c"baseBranch")?),
                (
                    "residency",
                    text(
                        p,
                        if planned {
                            "planned"
                        } else if exists(p, location)? {
                            "resident"
                        } else {
                            "hibernated"
                        },
                    )?,
                ),
                (
                    "pins",
                    strings(
                        p,
                        if planned {
                            &[]
                        } else {
                            &["legacy_resident_retained"]
                        },
                    )?,
                ),
            ],
        )?],
    )?;
    rc(p, c"bind", &[id, w.get(c"id")?])?;
    Ok(w)
}
fn live<'a>(p: L<'a>, id: L<'a>) -> Result<bool> {
    Ok(call(
        root(p)?.get(c"native")?,
        c"sessionRuntimeIsChatStateBusy",
        &[dc(p, c"getState", &[id])?],
    )?
    .truthy()?
        || dc(p, c"hasBackground", &[id])?.truthy()?
        || dc(p, c"streamBusy", &[id])?.truthy()?)
}
fn siblings<'a>(p: L<'a>, owner_id: L<'a>, exclude: Option<L<'a>>, filter: bool) -> Result<bool> {
    let rs = records(p)?;
    for i in 0..length(rs)? {
        let r = rs.element(i)?;
        let id = r.get(c"id")?;
        if exclude.map(|v| id.equals(v)).transpose()?.unwrap_or(false)
            || (filter && !applicable(r)?)
        {
            continue;
        }
        if or(r.get(c"workspaceOwnerSessionId")?, id)?.equals(owner_id)? && live(p, id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn lease<'a>(p: L<'a>, w: L<'a>) -> Result<L<'a>> {
    rc(p, c"lease", &[w])
}
fn transition<'a>(p: L<'a>, l: L<'a>, state: &str) -> Result<L<'a>> {
    rc(p, c"transition", &[l, text(p, state)?])
}
fn release_lease<'a>(p: L<'a>, l: L<'a>, stopped: bool, reason: L<'a>) -> Result<L<'a>> {
    rc(
        p,
        c"release",
        &[
            l,
            fields(p, &[("stopped", flag(p, stopped)?), ("reason", reason)])?,
        ],
    )
}
fn disarm<'a>(p: L<'a>, id: L<'a>) -> Result<()> {
    delete(p.get(c"blockedSince")?, id)?;
    delete(p.get(c"stuckNoticed")?, id)?;
    Ok(())
}
fn finally<'a>(v: L<'a>, c: L<'a>, action: Action) -> Result<L<'a>> {
    call(
        resolved(v)?,
        c"finally",
        &[function(c, "finally", 0, 0, action)?],
    )
}
fn tick_drains(p: L<'_>) -> Result<()> {
    let entries = list(p.get(c"active")?)?;
    entries.for_each(|pair| {
        let permit = pair.element(1)?;
        match employee_locks::heartbeat(p, permit) {
            Ok(work) if !work.nullish()? => {
                let context = fields(p, &[("p", p), ("sessionId", pair.element(0)?)])?;
                recover(work, context, |context, a| {
                    event(
                        context.get(c"p")?,
                        "employee_lease_heartbeat_failed",
                        &[
                            ("sessionId", context.get(c"sessionId")?),
                            ("error", a[0].optional(c"code")?),
                        ],
                    )?;
                    undef(context)
                })?;
            }
            Ok(_) => {}
            Err(error) => event(
                p,
                "employee_lease_heartbeat_failed",
                &[
                    ("sessionId", pair.element(0)?),
                    ("error", text(p, &error.reason)?),
                ],
            )?,
        }
        if permit.get(c"terminal")?.truthy()? {
            release::drain(p, pair.element(0)?, permit)?;
        }
        Ok(())
    })
}
fn create<'a>(ports: L<'a>, d: L<'a>) -> Result<L<'a>> {
    if !callable(ports.get(c"native")?.get(c"RustWorkspaceRelease")?)? {
        return Err(error_value(ports, "workspace_release_native_unavailable")?.throw_error());
    }
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", d),
            ("closed", flag(ports, false)?),
            ("lastResidencyReclaimAt", num(ports, 0.)?),
        ],
    )?;
    for key in [c"active", c"lastReleasedCode", c"blockedSince"] {
        p.set(key, map(p)?)?;
    }
    for key in [c"escalating", c"stuckNoticed"] {
        p.set(key, set(p)?)?;
    }
    p.set(c"permits", p.global()?.get(c"WeakSet")?.construct(&[])?)?;
    p.set(
        c"capture",
        or(
            d.get(c"captureCodeRevision")?,
            ports.get(c"captureCodeRevision")?,
        )?,
    )?;
    p.set(
        c"store",
        call(ports, c"createTaskShellStore", &[d.get(c"file")?])?,
    )?;
    p.set(
        c"registry",
        call(
            ports,
            c"createWorkspaceRegistry",
            &[store(p)?, d.get(c"budgets")?],
        )?,
    )?;
    p.set(
        c"evidence",
        call(
            ports,
            c"createDeliveryEvidence",
            &[store(p)?, pick(d, &[c"onIntegrationPublished"])?],
        )?,
    )?;
    let writers = d.get(c"writerEscalation")?;
    p.set(
        c"writers",
        if writers.truthy()? {
            writers
        } else {
            call(
                ports,
                c"createWriterEscalation",
                &[fields(
                    p,
                    &[("log", function(p, "log", 2, 2, |p, a| dc(p, c"log", a))?)],
                )?],
            )?
        },
    )?;
    let timer = p.global()?.get(c"setInterval")?.call_plain(&[
        function(p, "settle", 0, 0, |p, _| {
            tick_drains(p)?;
            maintenance::reap(p)?;
            maintenance::reclaim(p, false)?;
            maintenance::notice(p)?;
            undef(p)
        })?,
        num(p, 1000.)?,
    ])?;
    call(timer, c"unref", &[])?;
    p.set(c"timer", timer)?;
    let api = defaulted_methods(
        p,
        &[
            ("identify", 1, 1, |p, a| identify(p, a[0])),
            ("occupied", 1, 1, |p, a| {
                tick_drains(p)?;
                let w = identify(p, a[0])?;
                if !w.truthy()? {
                    return flag(p, false);
                }
                if siblings(p, owner(p, a[0])?.get(c"id")?, Some(a[0]), true)? {
                    return flag(p, true);
                }
                let reason = rc(p, c"available", &[w.get(c"id")?])?;
                flag(
                    p,
                    reason.truthy()? && !reason.is_string("workspace_resident_capacity")?,
                )
            }),
            ("hasActiveLease", 1, 1, |p, a| {
                let w = identify(p, a[0])?;
                flag(
                    p,
                    w.truthy()? && active_state(lease(p, w.get(c"id")?)?.optional(c"state")?)?,
                )
            }),
            ("beforeDeliver", 1, 1, |p, a| {
                async_result(p, || delivery::before(p, a[0]))
            }),
            ("assertPermit", 1, 2, |p, a| {
                delivery::assert_permit(p, a[0], with_default(a[1], obj(p)?)?)?;
                undef(p)
            }),
            ("starting", 3, 3, delivery::starting),
            ("spawned", 2, 2, delivery::spawned),
            ("bindTurn", 4, 4, delivery::bind_turn),
            ("finalized", 2, 2, release::finalized),
            ("settled", 2, 2, release::settled),
            ("optionsForTurn", 2, 2, |p, a| {
                let v = active(p, a[0])?;
                if applicable(record(p, a[0])?)?
                    && (!v.truthy()? || !v.get(c"turnId")?.equals(a[1].optional(c"turnId")?)?)
                {
                    return Err(fail(p, "workspace_turn_mismatch")?);
                }
                fields(
                    p,
                    &[
                        ("workspacePermit", v),
                        ("deliveryId", v.optional(c"deliveryId")?),
                    ],
                )
            }),
            ("initialize", 0, 0, |p, _| {
                records(p)?.for_each(|r| {
                    if let Err(e) = identify(p, r.get(c"id")?) {
                        let e = caught_value(p, e)?;
                        event(
                            p,
                            "workspace_identity_unresolved",
                            &[("sessionId", r.get(c"id")?), ("code", e.get(c"code")?)],
                        )?;
                    }
                    Ok(())
                })?;
                rc(
                    p,
                    c"recover",
                    &[function(p, "observe", 0, 0, |p, _| text(p, "unknown"))?],
                )?;
                let recovery = employee_locks::recover_stale(p)?;
                recover(recovery, p, |p, a| {
                    event(
                        p,
                        "employee_lease_recovery_failed",
                        &[("error", a[0].optional(c"code")?)],
                    )?;
                    undef(p)
                })?;
                undef(p)
            }),
            ("recordWriterActivity", 2, 2, |p, a| {
                delivery::activity(p, a[0], a[1])
            }),
            ("acquireProcessWriter", 1, 2, delivery::acquire_writer),
            ("finishProcessWriter", 2, 2, delivery::finish_writer),
            ("annotateWriterPid", 3, 3, delivery::annotate),
            ("noteBlockedDelivery", 1, 1, |p, a| {
                if !closed(p)? && a[0].truthy()? && !has(p.get(c"blockedSince")?, a[0])? {
                    put(p.get(c"blockedSince")?, a[0], date_now(p)?)?;
                }
                undef(p)
            }),
            ("noticeStuckBlocked", 0, 0, |p, _| {
                maintenance::notice(p)?;
                undef(p)
            }),
            ("stuckHint", 1, 1, |p, a| {
                if closed(p)?
                    || !has(p.get(c"blockedSince")?, a[0])?
                    || !maintenance::stuck(p, a[0])?.truthy()?
                {
                    null(p)
                } else {
                    text(p, "workspace_stuck_background")
                }
            }),
            ("escalate", 1, 2, |p, a| {
                async_result(p, || {
                    maintenance::escalate(p, a[0], with_default(a[1], obj(p)?)?)
                })
            }),
            ("withSeparationBarrier", 2, 2, |p, a| {
                async_result(p, || separation::run(p, a[0], a[1]))
            }),
            ("mergeHooks", 1, 1, |p, a| ec(p, c"hooks", a)),
            ("recoverEvidence", 1, 1, |p, a| ec(p, c"recover", a)),
            ("deliveryEvidence", 2, 2, |p, a| ec(p, c"summary", a)),
            ("verifyBaseline", 2, 2, |p, a| ec(p, c"verifyBaseline", a)),
            ("recordSeparationApplication", 1, 1, |p, a| {
                ec(p, c"recordSeparationApplication", a)
            }),
            ("capacityReason", 1, 1, |p, a| rc(p, c"available", a)),
            ("snapshot", 0, 0, |p, _| rc(p, c"snapshot", &[])),
            ("reconcileResidency", 0, 0, |p, _| {
                maintenance::reclaim(p, true)
            }),
            ("close", 0, 0, |p, _| {
                p.set(c"closed", flag(p, true)?)?;
                p.global()?
                    .get(c"clearInterval")?
                    .call_plain(&[p.get(c"timer")?])?;
                sc(p, c"close", &[])?;
                undef(p)
            }),
        ],
    )?;
    Ok(api)
}
#[napi]
pub fn workspace_admission_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[("createWorkspaceAdmission", 1, |p, a| create(p, a[0]))],
    )?
    .raw())
}
