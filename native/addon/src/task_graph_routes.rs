//! Read-only task graph aggregation. Live callbacks keep synchronous ordering and
//! identity; Rust owns merging, provenance, filtering, caps and failure envelopes.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn or<'a>(v: L<'a>, other: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    if v.truthy()? {
        Ok(v)
    } else {
        other()
    }
}
fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = vec![];
    v.for_each(|v| {
        out.push(v);
        Ok(())
    })?;
    Ok(out)
}
fn list(v: L<'_>) -> Result<L<'_>> {
    if v.is_array()? {
        Ok(v)
    } else {
        array(v)
    }
}
fn map(s: L<'_>) -> Result<L<'_>> {
    s.global()?.get(c"Map")?.construct(&[])
}
fn values(m: L<'_>) -> Result<Vec<L<'_>>> {
    rows(call(m, c"values", &[])?)
}
fn has<'a>(m: L<'a>, k: L<'a>) -> Result<bool> {
    call(m, c"has", &[k])?.truthy()
}
fn put<'a>(m: L<'a>, k: L<'a>, v: L<'a>) -> Result<()> {
    call(m, c"set", &[k, v])?;
    Ok(())
}
fn push<'a>(a: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
fn short(v: L<'_>, max: f64) -> Result<L<'_>> {
    let s = call(
        if v.nullish()? {
            text(v, "")?
        } else {
            string(v)?
        },
        c"trim",
        &[],
    )?;
    if !s.truthy()? {
        return null(v);
    }
    if s.get(c"length")?.number()? > max {
        call(
            call(s, c"slice", &[num(v, 0.)?, num(v, max - 1.)?])?,
            c"concat",
            &[text(v, "…")?],
        )
    } else {
        Ok(s)
    }
}
fn assert_deps(d: L<'_>) -> Result<L<'_>> {
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("task graph route dependencies are required"));
    }
    for k in [
        c"getBoard",
        c"taskGraphData",
        c"getRecord",
        c"directories",
        c"now",
    ] {
        let v = d.get(k)?;
        let valid = if k == c"directories" {
            v.truthy()? && callable(v.get(c"get")?)?
        } else {
            callable(v)?
        };
        if !valid {
            return Err(d.type_error(&format!(
                "task graph dependency missing: {}",
                k.to_string_lossy()
            )));
        }
    }
    Ok(d)
}
fn failure<'a>(api: L<'a>, prefix: L<'a>, err: L<'a>) -> Result<L<'a>> {
    let fallback = call(string(prefix)?, c"concat", &[text(api, " failed")?])?;
    let msg = if err.truthy()? && err.get(c"message")?.kind()? == sys::ValueType::napi_string {
        call(
            fallback,
            c"concat",
            &[text(api, ": ")?, err.get(c"message")?],
        )?
    } else {
        fallback
    };
    call(api, c"sanitizePublicText", &[msg, fallback])
}
fn props<'a>(out: L<'a>, src: L<'a>, keys: &[(&CStr, f64)]) -> Result<()> {
    for &(key, max) in keys {
        out.set(key, short(src.get(key)?, max)?)?;
    }
    Ok(())
}
fn numeric(v: L<'_>) -> Result<L<'_>> {
    or(v.global()?.get(c"Number")?.call_plain(&[v])?, || null(v))
}
fn edge<'a>(
    edges: L<'a>,
    nodes: L<'a>,
    shells: L<'a>,
    source: L<'a>,
    target: L<'a>,
    kind: &str,
    provenance: &str,
) -> Result<()> {
    if !source.truthy()?
        || !target.truthy()?
        || source.equals(target)?
        || !has(nodes, source)?
        || !(has(nodes, target)? || has(shells, target)?)
    {
        return Ok(());
    }
    raw_edge(edges, source, target, kind, provenance)
}
fn raw_edge<'a>(
    edges: L<'a>,
    source: L<'a>,
    target: L<'a>,
    kind: &str,
    provenance: &str,
) -> Result<()> {
    let key = call(
        string(source)?,
        c"concat",
        &[
            text(edges, "\0")?,
            string(target)?,
            text(edges, &format!("\0{kind}"))?,
        ],
    )?;
    put(
        edges,
        key,
        fields(
            edges,
            &[
                ("type", text(edges, kind)?),
                ("provenance", text(edges, provenance)?),
            ],
        )?,
    )
}
fn build<'a>(s: L<'a>, filter: L<'a>) -> Result<L<'a>> {
    let d = s.get(c"deps")?;
    let board = or(call(d, c"getBoard", &[])?, || fields(s, &[]))?;
    let object_part = |key: &CStr| -> Result<L<'a>> {
        let v = board.get(key)?;
        if v.truthy()? && object(v)? {
            Ok(v)
        } else {
            fields(s, &[])
        }
    };
    let tasks = object_part(c"tasks")?;
    let modules = object_part(c"modules")?;
    let groups = object_part(c"taskGroups")?;
    let deleted = s
        .global()?
        .get(c"Set")?
        .construct(&[list(board.get(c"deletedTaskIds")?)?])?;
    let state = or(call(d, c"taskGraphData", &[])?, || fields(s, &[]))?;
    let shell_tasks = list(state.get(c"tasks")?)?;
    let shell_shells = list(state.get(c"shells")?)?;
    let links = list(state.get(c"links")?)?;
    let relations = list(state.get(c"relations")?)?;
    let nodes = map(s)?;
    let shells = map(s)?;
    for pair in rows(call(s.global()?.get(c"Object")?, c"entries", &[tasks])?)? {
        let id = pair.element(0)?;
        let t = pair.element(1)?;
        if !t.truthy()? || !object(t)? {
            continue;
        }
        let dir = or(call(s.get(c"api")?, c"taskDirId", &[board, t])?, || {
            or(t.get(c"dirId")?, || null(s))
        })?;
        let mid = t.get(c"moduleId")?;
        let pending = mid.truthy()?
            && modules
                .get_key(mid)?
                .optional(c"source")?
                .is_string("classify")?;
        let sources = array(s)?;
        push(sources, text(s, "board")?)?;
        let n = fields(
            s,
            &[
                ("id", id),
                ("kind", text(s, "task")?),
                ("sources", sources),
                ("title", or(short(t.get(c"title")?, 160.)?, || Ok(id))?),
            ],
        )?;
        props(
            n,
            t,
            &[
                (c"status", 24.),
                (c"runState", 24.),
                (c"workflowStage", 40.),
                (c"origin", 24.),
            ],
        )?;
        n.set(c"dirId", dir)?;
        props(n, t, &[(c"mergedInto", 128.), (c"chatSessionId", 160.)])?;
        let refs = t.get(c"refs")?;
        n.set(
            c"refCount",
            if refs.is_array()? {
                t.get(c"refs")?.get(c"length")?
            } else {
                num(s, 0.)?
            },
        )?;
        n.set(c"updatedAt", numeric(t.get(c"updatedAt")?)?)?;
        n.set(c"deleted", flag(s, has(deleted, id)?)?)?;
        n.set(c"classifyPending", flag(s, pending)?)?;
        put(nodes, id, n)?;
    }
    shell_tasks.for_each(|t| {
        if !t.truthy()? || t.get(c"id")?.kind()? != sys::ValueType::napi_string {
            return Ok(());
        }
        let id = t.get(c"id")?;
        let previous = call(nodes, c"get", &[id])?;
        let n = if previous.truthy()? {
            previous
        } else {
            fields(
                s,
                &[
                    ("id", id),
                    ("kind", text(s, "task")?),
                    ("sources", array(s)?),
                ],
            )?
        };
        n.set(
            c"title",
            or(short(t.get(c"title")?, 160.)?, || {
                or(previous.optional(c"title")?, || Ok(id))
            })?,
        )?;
        n.set(
            c"dirId",
            or(previous.optional(c"dirId")?, || {
                short(t.get(c"dirId")?, 128.)
            })?,
        )?;
        props(
            n,
            t,
            &[
                (c"sessionId", 160.),
                (c"parentTaskId", 128.),
                (c"ownerShellId", 128.),
                (c"separatedFromTaskId", 128.),
                (c"forkedFromTaskId", 128.),
            ],
        )?;
        n.set(
            c"independentFromSessionId",
            short(t.get(c"independentFrom")?.optional(c"sessionId")?, 160.)?,
        )?;
        for k in [c"ready", c"adopted"] {
            n.set(k, flag(s, t.get(k)?.equals(flag(s, true)?)?)?)?;
        }
        n.set(c"createdAt", numeric(t.get(c"createdAt")?)?)?;
        let sources = n.get(c"sources")?;
        if !call(sources, c"includes", &[text(s, "shell")?])?.truthy()? {
            push(sources, text(s, "shell")?)?;
        }
        put(nodes, id, n)?;
        Ok(())
    })?;
    for n in values(nodes)? {
        let session = or(n.get(c"chatSessionId")?, || n.get(c"sessionId"))?;
        if session.truthy()? {
            let record = call(d, c"getRecord", &[session])?;
            let state = if record.truthy()? {
                record.get(c"taskState")?
            } else {
                record
            };
            if state.truthy()? {
                props(
                    n,
                    state,
                    &[(c"classifyState", 8.), (c"goal", 160.), (c"phase", 80.)],
                )?;
            }
        }
        let provisional = n.get(c"classifyPending")?.equals(flag(s, true)?)?
            || (call(n.get(c"sources")?, c"includes", &[text(s, "shell")?])?.truthy()?
                && !n.get(c"ready")?.equals(flag(s, true)?)?);
        n.set(c"provisional", flag(s, provisional)?)?;
        n.set(c"canonical", flag(s, !provisional)?)?;
    }
    shell_shells.for_each(|sh| {
        if !sh.truthy()? || sh.get(c"id")?.kind()? != sys::ValueType::napi_string {
            return Ok(());
        }
        let id = sh.get(c"id")?;
        let record = call(d, c"getRecord", &[sh.get(c"sourceSessionId")?])?;
        let label = if record.truthy()? {
            record.get(c"label")?
        } else {
            record
        };
        let title = or(short(label, 80.)?, || {
            call(
                text(s, "壳 ")?,
                c"concat",
                &[call(id, c"slice", &[num(s, 0.)?, num(s, 10.)?])?],
            )
        })?;
        let n = fields(
            s,
            &[("id", id), ("kind", text(s, "shell")?), ("title", title)],
        )?;
        props(
            n,
            sh,
            &[
                (c"dirId", 128.),
                (c"sourceSessionId", 160.),
                (c"currentTaskId", 128.),
            ],
        )?;
        n.set(c"archived", flag(s, sh.get(c"archivedAt")?.positive()?)?)?;
        let sources = array(s)?;
        push(sources, text(s, "shell")?)?;
        n.set(c"sources", sources)?;
        put(shells, id, n)?;
        Ok(())
    })?;
    let edges = map(s)?;
    for n in values(nodes)? {
        for (k, kind) in [
            (c"parentTaskId", "parent"),
            (c"mergedInto", "merged"),
            (c"separatedFromTaskId", "split_from"),
            (c"forkedFromTaskId", "fork_from"),
        ] {
            let target = n.get(k)?;
            if target.truthy()? {
                edge(edges, nodes, shells, n.get(c"id")?, target, kind, "derived")?;
            }
        }
    }
    for g in rows(call(s.global()?.get(c"Object")?, c"values", &[groups])?)? {
        if !g.truthy()? || !g.get(c"taskIds")?.is_array()? {
            continue;
        }
        let ids = g.get(c"taskIds")?;
        let root = g.get(c"rootTaskId")?;
        let root = if root.truthy()? && call(ids, c"includes", &[root])?.truthy()? {
            g.get(c"rootTaskId")?
        } else {
            ids.element(0)?
        };
        if !root.truthy()? {
            continue;
        }
        for id in rows(ids)? {
            edge(edges, nodes, shells, root, id, "group", "derived")?;
            let n = call(nodes, c"get", &[id])?;
            if n.truthy()? {
                n.set(c"groupId", short(g.get(c"id")?, 128.)?)?;
            }
        }
    }
    links.for_each(|l| {
        if !l.truthy()?
            || l.get(c"shellId")?.kind()? != sys::ValueType::napi_string
            || l.get(c"taskId")?.kind()? != sys::ValueType::napi_string
        {
            return Ok(());
        }
        if has(shells, l.get(c"shellId")?)? && has(nodes, l.get(c"taskId")?)? {
            raw_edge(
                edges,
                l.get(c"taskId")?,
                l.get(c"shellId")?,
                "shell-link",
                "derived",
            )?;
        }
        Ok(())
    })?;
    relations.for_each(|r| {
        if !r.truthy()?
            || r.get(c"fromTaskId")?.kind()? != sys::ValueType::napi_string
            || r.get(c"toTaskId")?.kind()? != sys::ValueType::napi_string
        {
            return Ok(());
        }
        edge(
            edges,
            nodes,
            shells,
            r.get(c"fromTaskId")?,
            r.get(c"toTaskId")?,
            if r.get(c"kind")?.is_string("group")? {
                "group"
            } else {
                "related"
            },
            "user",
        )?;
        Ok(())
    })?;
    let dir = if filter.truthy()? && !filter.is_string("all")? {
        filter
    } else {
        text(s, "all")?
    };
    if !dir.is_string("all")? {
        for m in [nodes, shells] {
            for n in values(m)? {
                if !n.get(c"dirId")?.equals(dir)? {
                    call(m, c"delete", &[n.get(c"id")?])?;
                }
            }
        }
    }
    let linked = map(s)?;
    for k in rows(call(edges, c"keys", &[])?)? {
        let id = call(k, c"split", &[text(s, "\0")?])?.element(1)?;
        if has(shells, id)? {
            put(linked, id, flag(s, true)?)?;
        }
    }
    for id in rows(call(shells, c"keys", &[])?)? {
        if !has(linked, id)? {
            call(shells, c"delete", &[id])?;
        }
    }
    let all = values(nodes)?;
    let truncated = all.len() > 800;
    let kept: Vec<_> = all.iter().copied().take(800).collect();
    let kept_ids = map(s)?;
    for n in &kept {
        put(kept_ids, n.get(c"id")?, flag(s, true)?)?;
    }
    let edge_list = array(s)?;
    let degree = map(s)?;
    for pair in rows(call(edges, c"entries", &[])?)? {
        let parts = call(pair.element(0)?, c"split", &[text(s, "\0")?])?;
        let source = parts.element(0)?;
        let target = parts.element(1)?;
        if !has(kept_ids, source)? || !(has(kept_ids, target)? || has(shells, target)?) {
            continue;
        }
        if edge_list.get(c"length")?.number()? >= 2400. {
            break;
        }
        let v = pair.element(1)?;
        push(
            edge_list,
            fields(
                s,
                &[
                    ("source", source),
                    ("target", target),
                    ("type", v.get(c"type")?),
                    ("provenance", v.get(c"provenance")?),
                ],
            )?,
        )?;
        for id in [source, target] {
            let count = or(call(degree, c"get", &[id])?, || num(s, 0.))?.number()?;
            put(degree, id, num(s, count + 1.)?)?;
        }
    }
    let shell_list = values(shells)?;
    let output = array(s)?;
    for n in kept.iter().chain(shell_list.iter()) {
        n.set(
            c"degree",
            or(call(degree, c"get", &[n.get(c"id")?])?, || num(s, 0.))?,
        )?;
        push(output, *n)?;
    }
    let projects = array(s)?;
    let by_dir = map(s)?;
    for n in all {
        let id = n.get(c"dirId")?;
        if !id.truthy()? {
            continue;
        }
        let p = call(by_dir, c"get", &[id])?;
        if p.undefined()? {
            let p = fields(s, &[("dirId", id), ("count", num(s, 1.)?)])?;
            put(by_dir, id, p)?;
            push(projects, p)?;
            continue;
        }
        p.set(c"count", num(s, p.get(c"count")?.number()? + 1.)?)?;
    }
    for p in rows(projects)? {
        let id = p.get(c"dirId")?;
        let directory = call(d.get(c"directories")?, c"get", &[id])?;
        let name = if directory.truthy()? {
            directory.get(c"name")?
        } else {
            directory
        };
        p.set(
            c"name",
            or(name, || call(id, c"slice", &[num(s, 0.)?, num(s, 8.)?]))?,
        )?;
    }
    call(
        projects,
        c"sort",
        &[function(s, "compare", 2, 2, |s, a| {
            num(
                s,
                a[1].get(c"count")?.number()? - a[0].get(c"count")?.number()?,
            )
        })?],
    )?;
    let meta = fields(
        s,
        &[
            ("dirId", dir),
            ("projects", projects),
            ("taskCount", num(s, kept.len() as f64)?),
            ("shellCount", num(s, shell_list.len() as f64)?),
            ("nodeCount", output.get(c"length")?),
            ("edgeCount", edge_list.get(c"length")?),
            ("truncated", flag(s, truncated)?),
            ("maxNodes", num(s, 800.)?),
        ],
    )?;
    fields(
        s,
        &[("nodes", output), ("edges", edge_list), ("meta", meta)],
    )
}
#[napi]
pub fn task_graph_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let api = L::new(&env, ports);
    let out = methods(
        api,
        &[
            ("assertTaskGraphDeps", 1, |_, a| assert_deps(a[0])),
            ("publicFailure", 2, |api, a| failure(api, a[0], a[1])),
            ("createTaskGraphRoutes", 1, |api, a| {
                let s = fields(api, &[("api", api), ("deps", assert_deps(a[0])?)])?;
                let out = methods(
                    s,
                    &[
                        ("buildTaskGraph", 1, |s, a| build(s, a[0])),
                        ("buildHostGraph", 1, |s, a| match build(s, a[0]) {
                            Ok(graph) => fields(s, &[("graph", graph)]),
                            Err(err) => {
                                let cause = match s.exception_value()? {
                                    Some(v) => v,
                                    None => error_value(s, &err.reason)?,
                                };
                                let body = fields(
                                    s,
                                    &[(
                                        "error",
                                        failure(
                                            s.get(c"api")?,
                                            text(s, "task graph build")?,
                                            cause,
                                        )?,
                                    )],
                                )?;
                                fields(
                                    s,
                                    &[(
                                        "reply",
                                        fields(s, &[("status", num(s, 500.)?), ("body", body)])?,
                                    )],
                                )
                            }
                        }),
                    ],
                )?;
                call(s.global()?.get(c"Object")?, c"freeze", &[out])
            }),
        ],
    )?;
    out.set(c"TASK_GRAPH_MAX_NODES", num(api, 800.)?)?;
    out.set(c"TASK_GRAPH_MAX_EDGES", num(api, 2400.)?)?;
    Ok(out.raw())
}
