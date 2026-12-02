//! Canonical live session contexts and workspace projections. Presenters consume
//! the same sampled runtime and retain the host record/Date/callback identities.
use crate::host_api::*;
use napi_derive::napi;

fn bounded<'a>(v: L<'a>, max: f64, fallback: L<'a>) -> Result<L<'a>> {
    if v.nullish()? || v.is_string("")? {
        return Ok(fallback);
    }
    call(string(v)?, c"slice", &[num(v, 0.)?, num(v, max)?])
}
fn timestamp(v: L<'_>) -> Result<L<'_>> {
    if v.nullish()? || v.is_string("")? {
        return null(v);
    }
    let ctor = v.global()?.get(c"Date")?;
    let date = if v.instance_of(ctor)? {
        v
    } else {
        ctor.construct(&[v])?
    };
    if call(date, c"getTime", &[])?.number()?.is_finite() {
        call(date, c"toISOString", &[])
    } else {
        null(v)
    }
}
fn dto<'a>(s: L<'a>, key: &std::ffi::CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?.get(c"dto")?, key, args)
}
fn present<'a>(s: L<'a>, value: L<'a>, selected: L<'a>) -> Result<L<'a>> {
    if !value.truthy()? {
        return null(s);
    }
    if !callable(selected)? {
        return Err(s.type_error("[session] selected presenter must be a function"));
    }
    selected.call_plain(&[value])
}
fn context<'a>(s: L<'a>, record: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !record.truthy()? || !object(record)? {
        return null(s);
    }
    if record.get(c"taskExecutionSlot")?.is_true()?
        && !options.get(c"includeTaskExecutionSlots")?.truthy()?
    {
        return null(s);
    }
    let bound = record.get(c"taskBoundTaskId")?;
    if bound.kind()? == sys::ValueType::napi_string
        && bound.truthy()?
        && !options.get(c"includeTaskBound")?.truthy()?
    {
        return null(s);
    }
    if !options.get(c"includeHidden")?.truthy()?
        && call(s.get(c"hidden")?, c"has", &[record.get(c"type")?])?.truthy()?
    {
        return null(s);
    }
    let runtime = call(s.get(c"runtime")?, c"read", &[record.get(c"id")?, record])?;
    let runtime = if runtime.truthy()? && object(runtime)? {
        runtime
    } else {
        fields(s, &[])?
    };
    fields(s, &[("record", record), ("runtime", runtime)])?.freeze()
}
fn contexts<'a>(s: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let source = call(s.get(c"records")?, c"list", &[])?;
    let symbol = s.global()?.get(c"Symbol")?.get(c"iterator")?;
    if !source.truthy()? || !callable(source.get_key(symbol)?)? {
        return Err(s.type_error("[session] records.list() must return an iterable"));
    }
    let result = array(s)?;
    let dir = options.get(c"dirId")?;
    let filter = options.get(c"filter")?;
    source.for_each(|record| {
        if !dir.undefined()? && record.truthy()? && !record.get(c"dirId")?.equals(dir)? {
            return Ok(());
        }
        if callable(filter)? && !filter.call_plain(&[record])?.truthy()? {
            return Ok(());
        }
        let value = context(s, record, options)?;
        if value.truthy()? {
            call(result, c"push", &[value])?;
        }
        Ok(())
    })?;
    Ok(result)
}
fn selected<'a>(s: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let v = options.get(c"presenter")?;
    Ok(if v.truthy()? { v } else { s.get(c"presenter")? })
}
fn get_context<'a>(s: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let key = string(if id.truthy()? { id } else { text(s, "")? })?;
    if !key.truthy()? {
        return null(s);
    }
    context(s, call(s.get(c"records")?, c"get", &[key])?, options)
}
fn session_presenter<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let r = value.get(c"record")?;
    let runtime = value.get(c"runtime")?;
    let out = fields(s, &[])?;
    for name in [
        "id",
        "dirId",
        "cli",
        "kind",
        "label",
        "model",
        "effectiveModel",
        "claudeWorkflow",
        "preferSubtasks",
        "effort",
        "effectiveEffort",
        "agent",
        "provider",
        "experimentalMode",
        "subagent",
        "autoCommit",
        "createdAt",
        "lastActivity",
        "clients",
        "active",
        "workspaceState",
        "lastWorkAt",
        "hibernatedAt",
        "mergeState",
        "unattended",
    ] {
        let key = text(s, name)?;
        let v = if name == "subagent" {
            let v = runtime.get_key(key)?;
            if v.undefined()? {
                r.get_key(key)?
            } else {
                v
            }
        } else if [
            "effectiveModel",
            "effectiveEffort",
            "lastActivity",
            "clients",
            "active",
            "mergeState",
        ]
        .contains(&name)
        {
            runtime.get_key(key)?
        } else {
            r.get_key(key)?
        };
        out.set_key(key, v)?;
    }
    dto(s, c"toSessionDto", &[out])
}
fn create_query<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let records = options.get(c"records")?;
    let runtime = options.get(c"runtime")?;
    let presenter = with_default(options.get(c"presenter")?, p.get(c"sessionDtoPresenter")?)?;
    call(
        p.get(c"addon")?,
        c"sessionAssertSessionRecordsPort",
        &[records],
    )?;
    call(
        p.get(c"addon")?,
        c"sessionAssertSessionRuntimePort",
        &[runtime],
    )?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("records", records),
            ("runtime", runtime),
            ("hidden", p.get(c"hidden")?),
        ],
    )?;
    if !callable(presenter)? {
        return Err(s.type_error("[session] presenter must be a function"));
    }
    s.set(c"presenter", presenter)?;
    defaulted_methods(
        s,
        &[
            ("context", 1, 2, |s, a| {
                context(s, a[0], default_object(a[1])?)
            }),
            ("getContext", 1, 2, |s, a| {
                get_context(s, a[0], default_object(a[1])?)
            }),
            ("listContexts", 0, 1, |s, a| {
                contexts(s, default_object(a[0])?)
            }),
            ("presentContext", 1, 2, |s, a| {
                present(s, a[0], with_default(a[1], s.get(c"presenter")?)?)
            }),
            ("project", 1, 2, |s, a| {
                let o = default_object(a[1])?;
                present(s, context(s, a[0], o)?, selected(s, o)?)
            }),
            ("get", 1, 2, |s, a| {
                let o = default_object(a[1])?;
                present(s, get_context(s, a[0], o)?, selected(s, o)?)
            }),
            ("list", 0, 1, |s, a| {
                let o = default_object(a[0])?;
                let chosen = selected(s, o)?;
                let out = array(s)?;
                contexts(s, o)?.for_each(|v| {
                    call(out, c"push", &[present(s, v, chosen)?])?;
                    Ok(())
                })?;
                Ok(out)
            }),
        ],
    )?
    .freeze()
}
fn workspace_entry<'a>(s: L<'a>, session: L<'a>, facts: L<'a>) -> Result<L<'a>> {
    let status = facts.get(c"status")?;
    let status = if call(s.get(c"ports")?.get(c"statuses")?, c"has", &[status])?.truthy()? {
        status
    } else {
        text(s, "idle")?
    };
    let out = spread(session)?;
    out.set(c"status", status)?;
    for (dest, src) in [
        (c"statusUpdatedAt", c"lastActivity"),
        (c"runStartedAt", c"runStartedAt"),
        (c"runEndedAt", c"runEndedAt"),
    ] {
        out.set(dest, timestamp(facts.get(src)?)?)?;
    }
    let n = facts.get(c"pendingNotes")?.explicit_number()?;
    out.set(
        c"pendingNotes",
        num(s, if n.is_nan() { 0. } else { n.floor().max(0.) })?,
    )?;
    out.set(
        c"summary",
        dto(
            s,
            c"sanitizePublicText",
            &[facts.get(c"summary")?, num(s, 1000.)?],
        )?,
    )?;
    out.set(c"summaryAt", timestamp(facts.get(c"summaryAt")?)?)?;
    out.set(
        c"classifyState",
        bounded(facts.get(c"classifyState")?, 40., null(s)?)?,
    )?;
    let goal = dto(
        s,
        c"sanitizePublicText",
        &[facts.get(c"goal")?, num(s, 1000.)?],
    )?;
    out.set(c"goal", if goal.truthy()? { goal } else { text(s, "")? })?;
    out.set(
        c"taskShortCode",
        bounded(facts.get(c"taskShortCode")?, 8., text(s, "")?)?,
    )?;
    out.set(
        c"phase",
        bounded(facts.get(c"phase")?, 80., text(s, "idle")?)?,
    )?;
    out.set(
        c"auxUnhealthy",
        flag(s, facts.get(c"auxUnhealthy")?.is_true()?)?,
    )?;
    let n = facts.get(c"auxUnhealthySince")?.explicit_number()?;
    out.set(
        c"auxUnhealthySince",
        if n.is_finite() {
            num(s, facts.get(c"auxUnhealthySince")?.explicit_number()?)?
        } else {
            null(s)?
        },
    )?;
    dto(s, c"assertDtoSafe", &[out])
}
fn snapshot<'a>(s: L<'a>, id: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let raw = call(s.get(c"directories")?, c"get", &[id])?;
    if !raw.truthy()? || !raw.get(c"id")?.truthy()? {
        return null(s);
    }
    let label = raw.get(c"label")?;
    let label = if label.truthy()? {
        label
    } else {
        raw.get(c"name")?
    };
    let directory = dto(
        s,
        c"assertDtoSafe",
        &[fields(
            s,
            &[
                ("id", string(raw.get(c"id")?)?),
                ("label", bounded(label, 160., null(s)?)?),
            ],
        )?],
    )?;
    let query = s.get(c"sessionQuery")?;
    let source = call(query, c"listContexts", &[fields(s, &[("dirId", id)])?])?;
    let out = array(s)?;
    let presenter = options.get(c"presenter")?;
    source.for_each(|ctx| {
        let record = ctx.get(c"record")?;
        let facts = call(
            s.get(c"workspaceFacts")?,
            c"read",
            &[record.get(c"id")?, record],
        )?;
        let facts = if facts.truthy()? && object(facts)? {
            facts
        } else {
            fields(s, &[])?
        };
        let value = if !presenter.undefined()? {
            if !callable(presenter)? {
                return Err(s.type_error("[session] workspace presenter must be a function"));
            }
            presenter.call_plain(&[fields(
                s,
                &[("directory", directory), ("facts", facts), ("session", ctx)],
            )?
            .freeze()?])?
        } else {
            workspace_entry(s, call(query, c"presentContext", &[ctx])?, facts)?
        };
        call(out, c"push", &[value])?;
        Ok(())
    })?;
    let out = fields(
        s,
        &[
            ("directory", directory),
            ("sessions", out),
            ("count", out.get(c"length")?),
        ],
    )?;
    if presenter.undefined()? {
        dto(s, c"assertDtoSafe", &[out])
    } else {
        Ok(out)
    }
}
fn create_workspace<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let query = options.get(c"sessionQuery")?;
    let directories = options.get(c"directories")?;
    let facts = options.get(c"workspaceFacts")?;
    if !query.truthy()?
        || !callable(query.get(c"listContexts")?)?
        || !callable(query.get(c"presentContext")?)?
    {
        return Err(p.type_error("[session] sessionQuery canonical context methods are required"));
    }

    call(
        p.get(c"addon")?,
        c"sessionAssertDirectoryRecordsPort",
        &[directories],
    )?;
    call(
        p.get(c"addon")?,
        c"sessionAssertWorkspaceFactsPort",
        &[facts],
    )?;
    let s = fields(
        p,
        &[
            ("ports", p),
            ("sessionQuery", query),
            ("directories", directories),
            ("workspaceFacts", facts),
        ],
    )?;
    defaulted_methods(
        s,
        &[
            ("snapshot", 1, 2, |s, a| {
                snapshot(s, a[0], default_object(a[1])?)
            }),
            ("fleet", 0, 1, |s, a| {
                let options = default_object(a[0])?;
                let source = call(s.get(c"directories")?, c"list", &[])?;
                if !source.truthy()?
                    || !callable(source.get_key(s.global()?.get(c"Symbol")?.get(c"iterator")?)?)?
                {
                    return Err(
                        s.type_error("[session] directories.list() must return an iterable")
                    );
                }
                let workspaces = array(s)?;
                source.for_each(|row| {
                    if row.truthy()? {
                        let v = snapshot(s, row.get(c"id")?, options)?;
                        if v.truthy()? {
                            call(workspaces, c"push", &[v])?;
                        }
                    }
                    Ok(())
                })?;
                let out = fields(
                    s,
                    &[
                        ("workspaces", workspaces),
                        ("count", workspaces.get(c"length")?),
                    ],
                )?;
                if options.get(c"presenter")?.undefined()? {
                    dto(s, c"assertDtoSafe", &[out])
                } else {
                    Ok(out)
                }
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn session_queries_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    for (key, items) in [
        (c"hidden", vec!["aux", "gateway"]),
        (
            c"statuses",
            vec![
                "idle",
                "thinking",
                "editing",
                "running",
                "waiting",
                "background",
                "succeeded",
                "completed",
                "error",
            ],
        ),
    ] {
        p.set(
            key,
            p.global()?
                .get(c"Set")?
                .construct(&[p.from_value(&V::Array(items.into_iter().map(V::from).collect()))?])?,
        )?;
    }
    let presenter = function(
        fields(p, &[("ports", p)])?,
        "sessionDtoPresenter",
        1,
        1,
        |s, a| session_presenter(s, a[0]),
    )?;
    p.set(c"sessionDtoPresenter", presenter)?;
    Ok(fields(
        p,
        &[
            (
                "query",
                fields(
                    p,
                    &[
                        ("HIDDEN_SESSION_TYPES", p.get(c"hidden")?),
                        ("sessionDtoPresenter", presenter),
                        (
                            "createSessionQueryService",
                            function(p, "createSessionQueryService", 0, 1, |p, a| {
                                create_query(p, default_object(a[0])?)
                            })?,
                        ),
                    ],
                )?,
            ),
            (
                "workspace",
                fields(
                    p,
                    &[
                        ("WORKSPACE_STATUSES", p.get(c"statuses")?),
                        (
                            "workspaceEntry",
                            function(
                                fields(p, &[("ports", p)])?,
                                "workspaceEntry",
                                1,
                                2,
                                |s, a| workspace_entry(s, a[0], default_object(a[1])?),
                            )?,
                        ),
                        (
                            "createWorkspaceService",
                            function(p, "createWorkspaceService", 0, 1, |p, a| {
                                create_workspace(p, default_object(a[0])?)
                            })?,
                        ),
                    ],
                )?,
            ),
        ],
    )?
    .raw())
}
