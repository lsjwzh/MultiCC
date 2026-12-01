//! Synchronous registry policy over the existing Rust task-store transaction owner.
//! Live N-API values preserve injected store/observer identity and rollback errors.
//! Node crypto is only a Buffer-compatible hashing / OS UUID port; remove it when
//! the native crypto boundary supports the same accepted JS byte views.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn active(v: L<'_>) -> Result<bool> {
    for state in [
        "reserved",
        "materializing",
        "starting",
        "running",
        "uncertain",
    ] {
        if v.is_string(state)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn pressure(v: L<'_>) -> Result<bool> {
    for code in [
        "workspace_busy",
        "workspace_execution_capacity",
        "workspace_restore_capacity",
        "workspace_resident_capacity",
    ] {
        if v.is_string(code)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn fail<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    let e = error_value(p, code)?;
    e.set(c"code", text(p, code)?)?;
    e.set(c"status", num(p, 409.)?)?;
    e.set(c"backpressure", flag(p, pressure(text(p, code)?)?)?)?;
    Err(e.throw_error())
}
fn read<'a>(f: L<'a>, kind: &str, id: L<'a>) -> Result<L<'a>> {
    call(
        f.get(c"store")?,
        c"get",
        &[text(f, &format!("workspace:{kind}"))?, id],
    )
}
fn write<'a>(f: L<'a>, kind: &str, id: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(
        f.get(c"store")?,
        c"set",
        &[text(f, &format!("workspace:{kind}"))?, id, value],
    )
}
fn rows<'a>(f: L<'a>, kind: &str) -> Result<L<'a>> {
    let store = f.get(c"store")?;
    let method = if store.get(c"cachedList")?.truthy()? {
        c"cachedList"
    } else {
        c"list"
    };
    call(store, method, &[text(f, &format!("workspace:{kind}"))?])
}
fn leases(f: L<'_>) -> Result<L<'_>> {
    call(
        rows(f, "lease")?,
        c"filter",
        &[function(f, "active", 1, 1, |f, a| {
            flag(f, active(a[0].get(c"state")?)?)
        })?],
    )
}
fn clock(f: L<'_>) -> Result<L<'_>> {
    f.get(c"now")?.call_plain(&[])
}
fn transition<'a>(f: L<'a>, lease: L<'a>, state: L<'a>, extra: L<'a>) -> Result<L<'a>> {
    let result = (|| {
        let input = fields(
            f,
            &[
                ("workspaceId", lease.get(c"workspaceId")?),
                ("leaseId", lease.get(c"id")?),
                ("epoch", f.get(c"epoch")?),
                ("state", state),
                ("fields", with_default(extra, obj(f)?)?),
                ("now", clock(f)?),
            ],
        )?;
        call(f.get(c"store")?, c"workspaceTransition", &[input])
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            let e = caught_value(f, e)?;
            let code = e.get(c"code")?;
            if code.is_string("workspace_lease_stale")?
                || code.is_string("workspace_lease_released")?
            {
                e.set(c"status", num(f, 409.)?)?;
                e.set(c"backpressure", flag(f, false)?)?;
            }
            Err(e.throw_error())
        }
    }
}
fn tx<'a>(f: L<'a>, op: &str, args: &[L<'a>]) -> Result<L<'a>> {
    let state = fields(
        f,
        &[
            ("owner", f),
            ("args", array_of(f, args)?),
            ("op", text(f, op)?),
        ],
    )?;
    call(
        f.get(c"store")?,
        c"transaction",
        &[function(state, "transaction", 0, 0, |s, _| transaction(s))?],
    )
}
fn transaction(s: L<'_>) -> Result<L<'_>> {
    let f = s.get(c"owner")?;
    let a = s.get(c"args")?;
    let first = a.get_key(num(s, 0.)?)?;
    let second = a.get_key(num(s, 1.)?)?;
    match fold_string(s.get(c"op")?)?.as_str() {
        "register" => {
            let id = second;
            let previous = read(f, "record", id)?;
            if previous.truthy()?
                && (!previous.get(c"dirId")?.equals(first.get(c"dirId")?)?
                    || !previous.get(c"branch")?.equals(first.get(c"branch")?)?)
            {
                return fail(f, "workspace_identity_conflict");
            }
            let binding = read(f, "binding", first.get(c"ownerId")?)?;
            if binding.truthy()? && !binding.get(c"workspaceId")?.equals(id)? {
                let bound = read(f, "record", binding.get(c"workspaceId")?)?;
                let lease = read(f, "lease", binding.get(c"workspaceId")?)?;
                let moved =
                    bound.truthy()? && !bound.get(c"dirId")?.equals(first.get(c"dirId")?)?;
                let quiescent = !lease.truthy()? || !active(lease.get(c"state")?)?;
                if !moved || !quiescent {
                    return fail(f, "workspace_binding_conflict");
                }
            }
            let workspace = if previous.truthy()? {
                previous
            } else {
                copy(
                    first,
                    &[
                        ("id", id),
                        ("version", num(f, 1.)?),
                        ("pins", or(first.get(c"pins")?, array(f)?)?),
                        ("createdAt", clock(f)?),
                        (
                            "residency",
                            or(first.get(c"residency")?, text(f, "planned")?)?,
                        ),
                    ],
                )?
            };
            if !previous.truthy()? {
                write(f, "record", id, workspace)?;
            }
            write(
                f,
                "binding",
                first.get(c"ownerId")?,
                fields(
                    f,
                    &[("sessionId", first.get(c"ownerId")?), ("workspaceId", id)],
                )?,
            )?;
            Ok(workspace)
        }
        "bind" => {
            if !read(f, "record", second)?.truthy()? {
                return fail(f, "workspace_not_found");
            }
            let old = read(f, "binding", first)?;
            if old.truthy()? && !old.get(c"workspaceId")?.equals(second)? {
                return fail(f, "workspace_binding_conflict");
            }
            write(
                f,
                "binding",
                first,
                fields(f, &[("sessionId", first), ("workspaceId", second)])?,
            )?;
            undef(f)
        }
        "resident" | "retain" => {
            transition(
                f,
                first,
                text(f, "reserved")?,
                fields(f, &[("materializing", flag(f, false)?)])?,
            )?;
            let w = read(f, "record", first.get(c"workspaceId")?)?;
            if s.get(c"op")?.is_string("resident")? {
                if !second.optional(c"head")?.truthy()? || !second.get(c"commonDir")?.truthy()? {
                    return fail(f, "workspace_validation_required");
                }
                let pins = call(
                    or(w.get(c"pins")?, array(f)?)?,
                    c"filter",
                    &[function(f, "pin", 1, 1, |f, a| {
                        flag(f, !a[0].is_string("materialization_failed")?)
                    })?],
                )?;
                let next = merged(
                    f,
                    &[
                        w,
                        second,
                        fields(
                            f,
                            &[
                                ("residency", text(f, "resident")?),
                                ("pins", pins),
                                ("version", add_number(w.get(c"version")?, 1.)?),
                            ],
                        )?,
                    ],
                )?;
                write(f, "record", w.get(c"id")?, next)?;
                Ok(next)
            } else {
                let pins = array(f)?;
                w.get(c"pins")?.for_each(|pin| push(pins, pin))?;
                push(pins, second)?;
                let pins = list(f.global()?.get(c"Set")?.construct(&[pins])?)?;
                write(
                    f,
                    "record",
                    w.get(c"id")?,
                    copy(w, &[("residency", text(f, "retained")?), ("pins", pins)])?,
                )?;
                undef(f)
            }
        }
        "recover" => {
            leases(f)?.for_each(|lease| {
                if lease.get(c"epoch")?.equals(f.get(c"epoch")?)? {
                    return Ok(());
                }
                let mut stopped = first.call_plain(&[lease])?.is_string("stopped")?;
                if stopped
                    && f.catch(|| {
                        call(
                            f.get(c"store")?,
                            c"writerLeaseAssertEmpty",
                            &[lease.get(c"workspaceId")?],
                        )
                    })?
                    .is_none()
                {
                    stopped = false;
                }
                let next = copy(
                    lease,
                    &[
                        ("epoch", f.get(c"epoch")?),
                        (
                            "state",
                            text(f, if stopped { "released" } else { "uncertain" })?,
                        ),
                        (
                            "materializing",
                            if stopped {
                                flag(f, false)?
                            } else {
                                lease.get(c"materializing")?
                            },
                        ),
                        (
                            "reason",
                            text(
                                f,
                                if stopped {
                                    "recovered_stopped"
                                } else {
                                    "launch_state_unknown"
                                },
                            )?,
                        ),
                    ],
                )?;
                write(f, "lease", lease.get(c"workspaceId")?, next)?;
                write(f, "operation", lease.get(c"operationId")?, next)?;
                Ok(())
            })?;
            undef(f)
        }
        "reclaim" => {
            let reclaimed = array(f)?;
            rows(f, "record")?.for_each(|record| {
                if !record.get(c"residency")?.is_string("resident")?
                    && !record.get(c"residency")?.is_string("retained")?
                {
                    return Ok(());
                }
                let lease = read(f, "lease", record.get(c"id")?)?;
                if lease.truthy()? && active(lease.get(c"state")?)? {
                    return Ok(());
                }
                if !first.call_plain(&[record])?.is_string("gone")? {
                    return Ok(());
                }
                write(
                    f,
                    "record",
                    record.get(c"id")?,
                    copy(
                        record,
                        &[
                            ("residency", text(f, "hibernated")?),
                            ("version", add_number(record.get(c"version")?, 1.)?),
                            ("reclaimedAt", clock(f)?),
                        ],
                    )?,
                )?;
                push(reclaimed, record.get(c"id")?)
            })?;
            Ok(reclaimed)
        }
        _ => unreachable!(),
    }
}
fn create<'a>(p: L<'a>, store: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let epoch = options.get(c"epoch")?;
    let epoch = if epoch.undefined()? {
        call(p.get(c"crypto")?, c"randomUUID", &[])?
    } else {
        epoch
    };
    let limits = obj(p)?;
    for (name, value) in [
        ("executionLimit", 64.),
        ("residentLimit", 128.),
        ("restoreLimit", 2.),
    ] {
        let v = with_default(options.get_key(text(p, name)?)?, num(p, value)?)?;
        limits.set_key(text(p, name)?, v)?;
    }
    let now = with_default(options.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    for name in [c"executionLimit", c"residentLimit", c"restoreLimit"] {
        let v = limits.get(name)?;
        if !safe_integer(v)? || v.number()? < 1. {
            return Err(p.type_error("positive workspace budgets required"));
        }
    }
    let f = fields(
        p,
        &[
            ("ports", p),
            ("store", store),
            ("epoch", epoch),
            ("limits", limits),
            ("now", now),
        ],
    )?;
    let api = defaulted_methods(
        f,
        &[
            ("register", 1, 1, |f, a| {
                for key in [c"ownerId", c"dirId", c"path", c"branch"] {
                    if !a[0].get(key)?.truthy()? {
                        return fail(f, "workspace_identity_missing");
                    }
                }
                let id = cat(
                    f,
                    &[
                        text(f, "ws_")?,
                        slice(hash(f, a[0].get(c"path")?)?, 0., Some(32.))?,
                    ],
                )?;
                tx(f, "register", &[a[0], id])
            }),
            ("bind", 2, 2, |f, a| tx(f, "bind", a)),
            ("acquire", 3, 3, |f, a| {
                let input = fields(
                    f,
                    &[
                        ("workspaceId", a[0]),
                        ("sessionId", a[1]),
                        ("requestId", a[2]),
                        ("epoch", f.get(c"epoch")?),
                    ],
                )?;
                input.spread_from(f.get(c"limits")?)?;
                // The clock belongs inside the catch boundary, as in the legacy API.
                let result = (|| {
                    input.set(c"now", clock(f)?)?;
                    call(f.get(c"store")?, c"workspaceAcquire", &[input])
                })();
                match result {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        let e = caught_value(f, e)?;
                        let code = e.get(c"code")?;
                        if !code.nullish()?
                            && call(code, c"startsWith", &[text(f, "workspace_")?])?.truthy()?
                        {
                            e.set(c"status", num(f, 409.)?)?;
                            e.set(c"backpressure", flag(f, pressure(code)?)?)?;
                        }
                        Err(e.throw_error())
                    }
                }
            }),
            ("transition", 2, 3, |f, a| transition(f, a[0], a[1], a[2])),
            ("resident", 2, 2, |f, a| tx(f, "resident", a)),
            ("retain", 2, 2, |f, a| tx(f, "retain", a)),
            ("release", 1, 2, |f, a| {
                let options = with_default(a[1], obj(f)?)?;
                let stopped = options.get(c"stopped")?;
                let reason = with_default(options.get(c"reason")?, text(f, "completed")?)?;
                if !stopped.is_true()? {
                    return transition(
                        f,
                        a[0],
                        text(f, "uncertain")?,
                        fields(f, &[("reason", text(f, "writer_stop_unverified")?)])?,
                    );
                }
                transition(
                    f,
                    a[0],
                    text(f, "released")?,
                    fields(f, &[("reason", reason), ("materializing", flag(f, false)?)])?,
                )
            }),
            ("recover", 1, 1, |f, a| tx(f, "recover", a)),
            ("reclaim", 1, 1, |f, a| tx(f, "reclaim", a)),
            ("available", 1, 1, |f, a| {
                call(
                    f.get(c"store")?,
                    c"workspaceAvailable",
                    &[merged(
                        f,
                        &[fields(f, &[("workspaceId", a[0])])?, f.get(c"limits")?],
                    )?],
                )
            }),
            ("workspace", 1, 1, |f, a| read(f, "record", a[0])),
            ("binding", 1, 1, |f, a| read(f, "binding", a[0])),
            ("lease", 1, 1, |f, a| read(f, "lease", a[0])),
            ("snapshot", 0, 0, |f, _| {
                fields(
                    f,
                    &[
                        ("workspaces", rows(f, "record")?),
                        ("leases", leases(f)?),
                        (
                            "budgets",
                            fields(
                                f,
                                &[
                                    ("executionLimit", f.get(c"limits")?.get(c"executionLimit")?),
                                    ("residentLimit", f.get(c"limits")?.get(c"residentLimit")?),
                                    ("residentLimitScope", text(f, "directory")?),
                                    ("restoreLimit", f.get(c"limits")?.get(c"restoreLimit")?),
                                ],
                            )?,
                        ),
                    ],
                )
            }),
        ],
    )?;
    api.set(c"epoch", epoch)?;
    Ok(api)
}
#[napi]
pub fn workspace_registry_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[("createWorkspaceRegistry", 1, 2, |p, a| {
            create(p, a[0], a[1])
        })],
    )?
    .raw())
}
