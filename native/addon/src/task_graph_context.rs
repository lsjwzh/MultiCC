//! Synchronous graph traversal and service composition. Host callbacks retain
//! their live identity; ranking, selection and hashing use existing Rust owners.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = vec![];
    v.for_each(|r| {
        out.push(r);
        Ok(())
    })?;
    Ok(out)
}
fn or<'a>(a: L<'a>, b: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    if a.truthy()? {
        Ok(a)
    } else {
        b()
    }
}
fn num(s: L<'_>, n: f64) -> Result<L<'_>> {
    s.from_value(&V::Number(n))
}
fn nil(s: L<'_>) -> Result<L<'_>> {
    s.from_value(&V::Null)
}
fn push<'a>(a: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
fn empty(s: L<'_>) -> Result<L<'_>> {
    fields(s, &[("text", text(s, "")?), ("sources", array(s)?)])
}
fn clip(v: L<'_>, max: f64) -> Result<L<'_>> {
    let v = if v.nullish()? {
        text(v, "")?
    } else {
        string(v)?
    };
    let re = v
        .global()?
        .get(c"RegExp")?
        .construct(&[text(v, "\\s+")?, text(v, "g")?])?;
    let v = call(call(v, c"replace", &[re, text(v, " ")?])?, c"trim", &[])?;
    if v.get(c"length")?.number()? > max {
        call(
            call(v, c"slice", &[num(v, 0.)?, num(v, max - 1.)?])?,
            c"concat",
            &[text(v, "…")?],
        )
    } else {
        Ok(v)
    }
}
fn last(snapshot: L<'_>) -> Result<L<'_>> {
    let messages = snapshot.optional(c"messages")?;
    if messages.is_array()? {
        let length = messages.get(c"length")?.number()? as u32;
        for index in (0..length).rev() {
            let m = messages.element(index)?;
            if !m.truthy()? || !m.get(c"role")?.is_string("assistant")? {
                continue;
            }
            let mut skip = false;
            for k in [
                c"partial",
                c"error",
                c"cancelled",
                c"_interim",
                c"inProgress",
            ] {
                if m.get(k)?.truthy()? {
                    skip = true;
                    break;
                }
            }
            if skip {
                continue;
            }
            for k in [c"content", c"evidenceExcerpt"] {
                let v = m.get(k)?;
                if v.kind()? == sys::ValueType::napi_string && call(v, c"trim", &[])?.truthy()? {
                    return Ok(v);
                }
            }
        }
    }
    text(snapshot, "")
}
fn port<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"ports")?, k, args)
}
fn title<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let r = or(port(s, c"task", &[id])?, || port(s, c"boardTask", &[id]))?;
    or(
        if r.truthy()? {
            clip(r.get(c"title")?, 120.)?
        } else {
            r
        },
        || Ok(id),
    )
}
fn line<'a>(s: L<'a>, prefix: &str, id: L<'a>, suffix: L<'a>) -> Result<L<'a>> {
    call(text(s, prefix)?, c"concat", &[title(s, id)?, suffix])
}
fn source<'a>(s: L<'a>, id: L<'a>, kind: &str, excerpt: L<'a>) -> Result<L<'a>> {
    let api = s.get(c"api")?;
    fields(
        s,
        &[
            (
                "id",
                call(text(s, &format!("graph:{kind}:"))?, c"concat", &[id])?,
            ),
            ("mode", text(s, &format!("graph:{kind}"))?),
            ("version", call(api, c"hash", &[excerpt])?),
            ("taskId", id),
            ("taskName", title(s, id)?),
            ("kind", text(s, kind)?),
            ("excerpt", excerpt),
            ("truncated", call(excerpt, c"includes", &[text(s, "…")?])?),
            ("estimatedTokens", call(api, c"estimateTokens", &[excerpt])?),
        ],
    )
}
fn detail<'a>(api: L<'a>, ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    let id = options.get(c"taskId")?;
    let budget = with_default(options.get(c"tokenBudget")?, num(api, 1200.)?)?;
    let query = with_default(options.get(c"query")?, text(api, "")?)?;
    if !ports.truthy()? || id.kind()? != sys::ValueType::napi_string || !id.truthy()? {
        return empty(api);
    }
    for k in [
        c"task",
        c"boardTask",
        c"groupOf",
        c"linkedTaskIds",
        c"snapshot",
        c"readTaskMemory",
    ] {
        if !callable(ports.get(k)?)? {
            return empty(api);
        }
    }
    let s = fields(api, &[("api", api), ("ports", ports)])?;
    let this = port(s, c"task", &[id])?;
    let board = port(s, c"boardTask", &[id])?;
    let dir = or(this.optional(c"dirId")?, || {
        or(board.optional(c"dirId")?, || nil(s))
    })?;
    let parent_id = or(this.optional(c"parentTaskId")?, || {
        or(board.optional(c"parentTaskId")?, || nil(s))
    })?;
    let sources = array(s)?;
    if parent_id.truthy()? {
        let parent = port(s, c"task", &[parent_id])?;
        push(
            sources,
            source(
                s,
                parent_id,
                "parent",
                line(s, "· 父任务 ", parent_id, text(s, "")?)?,
            )?,
        )?;
        let memory = if parent.truthy()? {
            clip(
                port(
                    s,
                    c"readTaskMemory",
                    &[or(parent.get(c"dirId")?, || Ok(dir))?, parent_id],
                )?,
                700.,
            )?
        } else {
            text(s, "")?
        };
        if memory.truthy()? {
            let excerpt = call(text(s, "  父任务记忆（节选）：")?, c"concat", &[memory])?;
            push(sources, source(s, parent_id, "memory", excerpt)?)?;
        }
        if parent.truthy()? && parent.get(c"parentTaskId")?.truthy()? {
            let grand = parent.get(c"parentTaskId")?;
            push(
                sources,
                source(
                    s,
                    grand,
                    "grandparent",
                    line(s, "· 祖父任务 ", grand, text(s, "（仅标题）")?)?,
                )?,
            )?;
        }
    }
    let group = port(s, c"groupOf", &[id])?;
    if group.truthy()? && group.get(c"taskIds")?.is_array()? {
        for member in rows(group.get(c"taskIds")?)? {
            if member.equals(id)? {
                continue;
            }
            let board = port(s, c"boardTask", &[member])?;
            let mut summary = text(s, "")?;
            if board.truthy()? {
                summary = board.get(c"description")?;
                if !summary.truthy()? {
                    let refs = board.get(c"refs")?;
                    if refs.is_array()? && refs.get(c"length")?.number()? > 0. {
                        summary = refs
                            .element(refs.get(c"length")?.number()? as u32 - 1)?
                            .get(c"excerpt")?;
                    }
                }
            }
            let summary = clip(or(summary, || text(s, ""))?, 200.)?;
            let suffix = if summary.truthy()? {
                call(text(s, "：")?, c"concat", &[summary])?
            } else {
                summary
            };
            push(
                sources,
                source(s, member, "group", line(s, "· 同组 ", member, suffix)?)?,
            )?;
        }
    }
    let siblings = or(port(s, c"linkedTaskIds", &[id])?, || array(s))?;
    for member in rows(siblings)? {
        if member.equals(id)? || member.equals(parent_id)? {
            continue;
        }
        let r = port(s, c"task", &[member])?;
        let mut ids = rows(or(r.optional(c"handoffSnapshotIds")?, || array(s))?)?;
        ids.extend(rows(or(r.optional(c"snapshotIds")?, || array(s))?)?);
        let mut conclusion = text(s, "")?;
        for snapshot in ids.into_iter().rev() {
            conclusion = clip(last(port(s, c"snapshot", &[snapshot])?)?, 260.)?;
            if conclusion.truthy()? {
                break;
            }
        }
        let suffix = if conclusion.truthy()? {
            call(text(s, "：")?, c"concat", &[conclusion])?
        } else {
            conclusion
        };
        push(
            sources,
            source(s, member, "shell", line(s, "· 同壳前序 ", member, suffix)?)?,
        )?;
    }
    if sources.get(c"length")?.number()? == 0. {
        return empty(s);
    }
    let seen = s.global()?.get(c"Set")?.construct(&[])?;
    call(seen, c"add", &[id])?;
    let mut related = vec![];
    // Preserve the old filter-before-map callback ordering.
    for source in rows(sources)? {
        let sid = source.get(c"taskId")?;
        if !port(s, c"task", &[sid])?.truthy()? && !port(s, c"boardTask", &[sid])?.truthy()? {
            continue;
        }
        if !source.get(c"kind")?.is_string("memory")? {
            if call(seen, c"has", &[sid])?.truthy()? {
                continue;
            }
            call(seen, c"add", &[sid])?;
        }
        related.push(source);
    }
    let ranks = array(s)?;
    for (i, source) in related.iter().enumerate() {
        let sid = source.get(c"taskId")?;
        let r = or(port(s, c"task", &[sid])?, || port(s, c"boardTask", &[sid]))?;
        let source_dir = or(r.optional(c"dirId")?, || nil(s))?;
        source.set(c"atomic", flag(s, true)?)?;
        source.set(c"sourceDirId", source_dir)?;
        let base = match fold_string(source.get(c"kind")?)?.as_str() {
            "parent" => 500.,
            "memory" => 450.,
            "grandparent" => 300.,
            "group" => 200.,
            "shell" => 100.,
            _ => 0.,
        };
        let relevance = call(api, c"relevance", &[query, source.get(c"excerpt")?])?.number()?;
        let priority = num(s, base + relevance.min(15.) * 10.)?;
        source.set(c"priority", priority)?;
        let matched = call(api, c"relevance", &[query, source.get(c"excerpt")?])?.truthy()?;
        source.set(
            c"reason",
            text(
                s,
                if matched {
                    "query_and_relation"
                } else {
                    "relation"
                },
            )?,
        )?;
        push(
            ranks,
            fields(
                s,
                &[
                    ("index", num(s, i as f64)?),
                    ("sourceDirId", source_dir),
                    ("priority", priority),
                ],
            )?,
        )?;
    }
    let input = json_call(
        s,
        c"stringify",
        fields(s, &[("dirId", dir), ("candidates", ranks)])?,
    )?;
    let ranked = json_call(s, c"parse", call(api, c"rank", &[input])?)?;
    let candidates = array(s)?;
    for rank in rows(ranked)? {
        let candidate = spread(related[rank.get(c"index")?.number()? as usize])?;
        candidate.set(c"priority", rank.get(c"priority")?)?;
        push(candidates, candidate)?;
    }
    let header = line(
        s,
        "[任务图谱上下文｜相关历史资料，请核验状态] 当前任务 ",
        id,
        text(s, "\n")?,
    )?;
    let selected = call(
        api,
        c"selectContext",
        &[
            candidates,
            fields(
                s,
                &[
                    ("budget", budget),
                    ("header", header),
                    ("footer", text(s, "[任务图谱上下文结束]\n")?),
                ],
            )?,
        ],
    )?;
    let result = spread(selected)?;
    result.set(c"candidates", candidates)?;
    Ok(result)
}

fn read<'a>(
    s: L<'a>,
    key: &CStr,
    args: &[L<'a>],
    fallback: L<'a>,
    receiver: bool,
) -> Result<L<'a>> {
    let operation = || {
        let deps = s.get(c"deps")?;
        let f = deps.get(key)?;
        if f.nullish()? {
            return Ok(fallback);
        }
        or(
            if receiver {
                f.call(deps, args)?
            } else {
                f.call_plain(args)?
            },
            || Ok(fallback),
        )
    };
    read_result(s, operation, fallback)
}
fn read_result<'a>(
    s: L<'a>,
    operation: impl FnOnce() -> Result<L<'a>>,
    fallback: L<'a>,
) -> Result<L<'a>> {
    match operation() {
        Ok(v) => Ok(v),
        Err(error) => {
            let reason = if let Some(e) = s.exception_value()? {
                e.get(c"message")?
            } else {
                text(s, &error.reason)?
            };
            push(s.get(c"diagnostics")?, fields(s, &[("reason", reason)])?)?;
            Ok(fallback)
        }
    }
}
fn service<'a>(owner: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let s = fields(
        owner,
        &[
            ("api", owner.get(c"api")?),
            ("deps", owner.get(c"deps")?),
            ("diagnostics", array(owner)?),
        ],
    )?;
    // Factory dependency property access is outside the legacy read try/catch.
    let get_board = s.get(c"deps")?.get(c"getBoard")?;
    let fallback_board = fields(s, &[])?;
    let board = read_result(
        s,
        || {
            if get_board.nullish()? {
                Ok(fallback_board)
            } else {
                or(get_board.call_plain(&[])?, || Ok(fallback_board))
            }
        },
        fallback_board,
    )?;
    let get_state = s.get(c"deps")?.get(c"taskGraphData")?;
    let fallback_state = fields(s, &[])?;
    let state = read_result(
        s,
        || {
            if get_state.nullish()? {
                Ok(fallback_state)
            } else {
                or(get_state.call_plain(&[])?, || Ok(fallback_state))
            }
        },
        fallback_state,
    )?;
    let tasks = s.global()?.get(c"Map")?.construct(&[])?;
    for task in rows(or(state.get(c"tasks")?, || array(s))?)? {
        call(tasks, c"set", &[task.get(c"id")?, task])?;
    }
    let links = or(state.get(c"links")?, || array(s))?;
    let shells = s.global()?.get(c"Set")?.construct(&[])?;
    for link in rows(links)? {
        if link.get(c"taskId")?.equals(args[0])? {
            call(shells, c"add", &[link.get(c"shellId")?])?;
        }
    }
    let related = s.global()?.get(c"Set")?.construct(&[])?;
    for link in rows(links)? {
        if call(shells, c"has", &[link.get(c"shellId")?])?.truthy()? {
            call(related, c"add", &[link.get(c"taskId")?])?;
        }
    }
    let links = call(s.global()?.get(c"Array")?, c"from", &[related])?;
    s.set(c"tasks", tasks)?;
    s.set(c"board", board)?;
    s.set(c"links", links)?;
    let ports = methods(
        s,
        &[
            ("task", 1, |s, a| {
                or(call(s.get(c"tasks")?, c"get", &[a[0]])?, || nil(s))
            }),
            ("boardTask", 1, |s, a| {
                let b = s.get(c"board")?;
                let ts = b.get(c"tasks")?;
                let t = if ts.nullish()? {
                    undef(s)?
                } else {
                    ts.get_key(a[0])?
                };
                if !t.truthy()? {
                    return nil(s);
                }
                let out = spread(t)?;
                let dir = or(t.get(c"dirId")?, || {
                    let modules = b.get(c"modules")?;
                    if modules.nullish()? {
                        undef(s)
                    } else {
                        modules.get_key(t.get(c"moduleId")?)?.optional(c"dirId")
                    }
                })?;
                out.set(c"dirId", dir)?;
                Ok(out)
            }),
            ("groupOf", 1, |s, a| {
                call(
                    s.get(c"api")?,
                    c"relatedTaskGroup",
                    &[s.get(c"board")?, a[0]],
                )
            }),
            ("linkedTaskIds", 0, |s, _| {
                call(
                    s.get(c"links")?,
                    c"sort",
                    &[function(s, "compare", 2, 2, |s, a| {
                        let tasks = s.get(c"tasks")?;
                        let b = or(
                            call(tasks, c"get", &[a[1]])?.optional(c"createdAt")?,
                            || num(s, 0.),
                        )?;
                        let a = or(
                            call(tasks, c"get", &[a[0]])?.optional(c"createdAt")?,
                            || num(s, 0.),
                        )?;
                        num(s, b.number()? - a.number()?)
                    })?],
                )
            }),
            ("snapshot", 1, |s, a| {
                read(s, c"getSnapshot", &[a[0]], nil(s)?, true)
            }),
            ("readTaskMemory", 2, |s, a| {
                read(s, c"readTaskMemory", a, text(s, "")?, true)
            }),
        ],
    )?;
    let options = fields(s, &[("taskId", args[0])])?;
    if args[1].truthy()? {
        options.spread_from(args[1])?;
    }
    let result = spread(detail(s.get(c"api")?, ports, options)?)?;
    result.set(c"diagnostics", s.get(c"diagnostics")?)?;
    Ok(result)
}
#[napi]
pub fn task_graph_context_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let api = L::new(&env, ports);
    let out = defaulted_methods(
        api,
        &[
            ("lastAssistantText", 1, 1, |_, a| last(a[0])),
            ("buildTaskGraphContextDetail", 1, 2, |api, a| {
                detail(api, a[0], a[1])
            }),
            ("buildTaskGraphContext", 1, 2, |api, a| {
                detail(api, a[0], a[1])?.get(c"text")
            }),
            ("createTaskGraphContextService", 1, 1, |api, a| {
                function(
                    fields(api, &[("api", api), ("deps", a[0])])?,
                    "taskGraphContextOf",
                    2,
                    2,
                    service,
                )
            }),
        ],
    )?;
    out.set(c"DEFAULT_TOKEN_BUDGET", num(api, 1200.)?)?;
    Ok(out.raw())
}
