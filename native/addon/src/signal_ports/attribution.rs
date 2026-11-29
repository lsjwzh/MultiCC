//! Attribution trust boundary and recent-context selection.
use super::{attribution_prompt as prompt, attribution_retrieval as retrieval, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let aliases = freeze(fields(
        p,
        &[
            ("planning", text(p, "planning")?),
            ("规划中", text(p, "planning")?),
            ("implementing", text(p, "implementing")?),
            ("实现中", text(p, "implementing")?),
            ("verifying", text(p, "verifying")?),
            ("验证中", text(p, "verifying")?),
            ("wrapping", text(p, "wrapping")?),
            ("收尾中", text(p, "wrapping")?),
            ("done", text(p, "done")?),
            ("已完成", text(p, "done")?),
        ],
    )?)?;
    let p = copy(p, &[("aliases", aliases)])?;
    let out = defaulted_methods(
        p,
        &[
            ("createClassifyStateMachine", 1, 1, |p, a| {
                call(
                    native(p)?,
                    c"createClassifyStateMachine",
                    &[
                        a[0],
                        fields(
                            p,
                            &[
                                ("attribution", p.get(c"api")?),
                                ("crypto", root(p)?.get(c"crypto")?),
                                ("shortCodes", root(p)?.get(c"shortCodes")?),
                            ],
                        )?,
                    ],
                )
            }),
            ("parseTaskAttribution", 1, 2, |p, a| {
                parse_attribution(p, a[0], default_object(a[1])?)
            }),
            ("parseDirectoryHint", 1, 2, |p, a| {
                hint(p, a[0], default_object(a[1])?)
            }),
            ("directoryEntries", 1, 1, |p, a| directories(p, a[0])),
            ("recentTaskContext", 1, 2, recent),
            ("attributionQueryText", 0, 1, |p, a| {
                retrieval::query(p, default_object(a[0])?)
            }),
            ("sessionTaskMap", 2, 2, |p, a| {
                retrieval::session_map(p, a[0], a[1])
            }),
            ("messageRelatedTasks", 2, 3, |p, a| {
                retrieval::messages(p, a[0], a[1], default_object(a[2])?)
            }),
            ("retrieveRelatedTasks", 1, 2, |p, a| {
                retrieval::retrieve(p, a[0], default_object(a[1])?)
            }),
            ("buildTaskAttributionSystemPrompt", 0, 1, |p, a| {
                prompt::system(p, default_object(a[0])?)
            }),
            ("buildTaskAttributionConversation", 1, 2, |p, a| {
                conversation(p, a[0], with_default(a[1], text(p, "")?)?)
            }),
        ],
    )?;
    out.set(c"DIRECTORY_HINT_LIMIT", num(p, 30.)?)?;
    out.set(c"RETRIEVAL_LIMIT", num(p, 5.)?)?;
    out.set(c"RETRIEVAL_MESSAGE_LIMIT", num(p, 3.)?)?;
    out.set(c"RETRIEVAL_RELATIVE_FLOOR", num(p, 0.35)?)?;
    p.set(c"api", out)?;
    Ok(out)
}
pub(super) fn clean(value: L<'_>) -> Result<L<'_>> {
    let name = replace(trim(value)?, "^[-—]+$", "", "")?;
    if length(name)? < 2 {
        text(value, "")
    } else {
        slice(name, 0., Some(60.))
    }
}
pub(super) fn directories<'a>(p: L<'a>, dirs: L<'a>) -> Result<L<'a>> {
    let value = if dirs.truthy()? && !dirs.is_array()? && callable(dirs.get(c"values")?)? {
        list(call(dirs, c"values", &[])?)?
    } else {
        dirs
    };
    let source = if value.is_array()? { value } else { array(p)? };
    let seen = set(p)?;
    let rows = array(p)?;
    for i in 0..length(source)? {
        let dir = source.element(i)?;
        let id = trim(dir.optional(c"id")?)?;
        if !id.truthy()? || has(seen, id)? {
            continue;
        }
        call(seen, c"add", &[id])?;
        let parts = call(
            str0(dir.optional(c"path")?)?,
            c"split",
            &[regex(p, r"[\\/]+", "")?],
        )?;
        let parts = call(parts, c"filter", &[p.global()?.get(c"Boolean")?])?;
        push(
            rows,
            fields(
                p,
                &[
                    ("id", id),
                    ("name", slice(trim(dir.optional(c"name")?)?, 0., Some(40.))?),
                    (
                        "tail",
                        slice(join(slice(parts, -2., None)?, "/")?, -48., None)?,
                    ),
                ],
            )?,
        )?;
        if length(rows)? >= 30 {
            break;
        }
    }
    Ok(rows)
}
fn hint<'a>(p: L<'a>, value: L<'a>, d: L<'a>) -> Result<L<'a>> {
    if !value.truthy()? || !object(value)? || value.is_array()? {
        return null(p);
    }
    if !eq(with_default(d.get(c"relation")?, text(p, "same")?)?, "new")?
        && !with_default(d.get(c"firstTurn")?, flag(p, false)?)?.is_true()?
    {
        return null(p);
    }
    let allowed = with_default(d.get(c"allowedDirIds")?, null(p)?)?;
    if allowed.nullish()? {
        return null(p);
    }
    let allowed = p.global()?.get(c"Set")?.construct(&[call(
        list(allowed)?,
        c"map",
        &[p.global()?.get(c"String")?],
    )?])?;
    if size(allowed)? == 0. {
        return null(p);
    }
    let id = trim(value.get(c"dirId")?)?;
    let current = trim(with_default(d.get(c"currentDirId")?, null(p)?)?)?;
    if !id.truthy()? || (current.truthy()? && id.equals(current)?) || !has(allowed, id)? {
        return null(p);
    }
    let reason = slice(trim(value.get(c"reason")?)?, 0., Some(240.))?;
    if !reason.truthy()? {
        return null(p);
    }
    fields(p, &[("dirId", id), ("reason", reason)])
}
fn thinking(value: L<'_>) -> Result<L<'_>> {
    let mut clean = str0(value)?;
    let marker = text(value, "<｜end▁of▁thinking｜>")?;
    let index = call(clean, c"indexOf", &[marker])?.number()?;
    if index != -1. {
        clean = slice(clean, index + length(marker)? as f64, None)?;
    }
    call(
        replace(clean, r"<think>[\s\S]*?</think>", "gi", "")?,
        c"trim",
        &[],
    )
}
fn json_object(value: L<'_>) -> Result<L<'_>> {
    let clean = replace(
        replace(thinking(value)?, r"^```(?:json)?\s*", "i", "")?,
        r"\s*```$",
        "",
        "",
    )?;
    let start = call(clean, c"indexOf", &[text(value, "{")?])?.number()?;
    let end = call(clean, c"lastIndexOf", &[text(value, "}")?])?.number()?;
    if start == -1. || end <= start {
        return null(value);
    }
    match parse(slice(clean, start, Some(end + 1.))?) {
        Ok(v) => {
            if v.truthy()? && object(v)? && !v.is_array()? {
                Ok(v)
            } else {
                null(value)
            }
        }
        Err(e) => {
            caught_value(value, e)?;
            null(value)
        }
    }
}
fn parse_attribution<'a>(p: L<'a>, value: L<'a>, d: L<'a>) -> Result<L<'a>> {
    let fallback = with_default(d.get(c"fallbackTaskId")?, null(p)?)?;
    let parsed = json_object(value)?;
    if parsed.truthy()? {
        let relation = if eq(
            call(str0(parsed.get(c"relation")?)?, c"toLowerCase", &[])?,
            "new",
        )? {
            "new"
        } else {
            "same"
        };
        let requested = trim(parsed.get(c"taskId")?)?;
        let related = trim(parsed.get(c"relatedTaskId")?)?;
        let allowed = d.get(c"allowedTaskIds")?;
        let allowed = if allowed.nullish()? {
            null(p)?
        } else {
            p.global()?.get(c"Set")?.construct(&[allowed])?
        };
        let existing = if requested.truthy()? && (!allowed.truthy()? || has(allowed, requested)?) {
            requested
        } else {
            or(fallback, null(p)?)?
        };
        let own_id = if relation == "same" {
            existing
        } else {
            fallback
        };
        let related = if related.truthy()?
            && !related.equals(own_id)?
            && (!allowed.truthy()? || has(allowed, related)?)
        {
            related
        } else {
            null(p)?
        };
        let dir_hint = hint(
            p,
            parsed.get(c"directoryHint")?,
            copy(d, &[("relation", text(p, relation)?)])?,
        )?;
        let goal_state = call(trim(parsed.get(c"goalState")?)?, c"toLowerCase", &[])?;
        let out = fields(
            p,
            &[
                (
                    "taskName",
                    clean(or(
                        parsed.get(c"taskName")?,
                        or(parsed.get(c"goal")?, parsed.get(c"title")?)?,
                    )?)?,
                ),
                (
                    "phase",
                    or(
                        p.get(c"aliases")?.get_key(trim(parsed.get(c"phase")?)?)?,
                        null(p)?,
                    )?,
                ),
                (
                    "goalState",
                    if eq(goal_state, "achieved")? || eq(goal_state, "interact")? {
                        call(
                            call(string(parsed.get(c"goalState")?)?, c"trim", &[])?,
                            c"toLowerCase",
                            &[],
                        )?
                    } else {
                        null(p)?
                    },
                ),
                ("relation", text(p, relation)?),
                (
                    "taskId",
                    if relation == "same" {
                        existing
                    } else {
                        null(p)?
                    },
                ),
                ("relatedTaskId", related),
                (
                    "memoryCandidate",
                    call(
                        root(p)?.get(c"distill")?,
                        c"cleanMemoryCandidate",
                        &[or(
                            parsed.get(c"memory_candidate")?,
                            parsed.get(c"memoryCandidate")?,
                        )?],
                    )?,
                ),
            ],
        )?;
        if eq(parsed.get(c"contextRelevance")?, "low")?
            && clean(parsed.get(c"splitTaskName")?)?.truthy()?
        {
            out.set(
                c"separation",
                fields(
                    p,
                    &[
                        ("title", clean(parsed.get(c"splitTaskName")?)?),
                        (
                            "reason",
                            slice(trim(parsed.get(c"relevanceReason")?)?, 0., Some(240.))?,
                        ),
                    ],
                )?,
            )?;
        }
        if dir_hint.truthy()? {
            out.set(c"directoryHint", dir_hint)?;
        }
        return Ok(out);
    }
    let cleaned = thinking(value)?;
    let lines = call(cleaned, c"split", &[text(p, "\n")?])?;
    let lines = call(
        lines,
        c"map",
        &[function(p, "", 1, 1, |_, a| call(a[0], c"trim", &[]))?],
    )?;
    let lines = call(lines, c"filter", &[p.global()?.get(c"Boolean")?])?;
    let name = clean(replace(
        or(lines.element(0)?, text(p, "")?)?,
        r"^(目标|task|goal)[:：]\s*",
        "i",
        "",
    )?)?;
    let structured = matches(cleaned, r"^\s*[{[]")?
        || matches(cleaned, r#""(relation|taskId|taskName|goal)"\s*:"#)?;
    let phase = call(
        replace(
            or(lines.element(1)?, text(p, "")?)?,
            r"^(阶段|phase)[:：]\s*",
            "i",
            "",
        )?,
        c"trim",
        &[],
    )?;
    let out = fields(
        p,
        &[
            ("taskName", name),
            ("phase", or(p.get(c"aliases")?.get_key(phase)?, null(p)?)?),
            ("goalState", null(p)?),
            ("relation", text(p, "same")?),
            ("taskId", or(fallback, null(p)?)?),
            ("relatedTaskId", null(p)?),
            ("memoryCandidate", null(p)?),
        ],
    )?;
    if !name.truthy()? || structured {
        out.set(c"unclassified", flag(p, true)?)?;
    }
    Ok(out)
}
fn recent<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let limit = with_default(default_object(a[1])?.get(c"limit")?, num(p, 6.)?)?;
    let source = if a[0].is_array()? { a[0] } else { array(p)? };
    let tasks = array(p)?;
    let by_id = map(p)?;
    for i in (0..length(source)?).rev() {
        if !((length(tasks)? as f64) < limit.number()?) {
            break;
        }
        let m = source.element(i)?;
        let id = trim(m.optional(c"taskId")?)?;
        if !id.truthy()? {
            continue;
        }
        let name = clean(or(
            m.get(c"taskName")?,
            or(m.get(c"taskText")?, text(p, "")?)?,
        )?)?;
        if has(by_id, id)? {
            let task = get(by_id, id)?;
            if !task.get(c"taskName")?.truthy()? && name.truthy()? {
                task.set(c"taskName", name)?;
            }
            continue;
        }
        let task = fields(p, &[("taskId", id), ("taskName", name)])?;
        put(by_id, id, task)?;
        push(tasks, task)?;
    }
    Ok(tasks)
}
fn conversation<'a>(p: L<'a>, history: L<'a>, reply: L<'a>) -> Result<L<'a>> {
    let source = if history.is_array()? {
        history
    } else {
        array(p)?
    };
    let parts = array(p)?;
    let mut count = 0;
    for i in (0..length(source)?).rev() {
        if count >= 20 {
            break;
        }
        let m = source.element(i)?;
        if !m.truthy()?
            || (!eq(m.get(c"role")?, "user")? && !eq(m.get(c"role")?, "assistant")?)
            || !m.get(c"content")?.truthy()?
        {
            continue;
        }
        let task = if m.get(c"taskId")?.truthy()? {
            cat(
                p,
                &[
                    text(p, " [任务 ")?,
                    or(m.get(c"taskName")?, text(p, "名称待提取")?)?,
                    text(p, " | ")?,
                    m.get(c"taskId")?,
                    text(p, "]")?,
                ],
            )?
        } else {
            text(p, "")?
        };
        call(
            parts,
            c"unshift",
            &[cat(
                p,
                &[
                    text(
                        p,
                        if eq(m.get(c"role")?, "user")? {
                            "用户"
                        } else {
                            "助手"
                        },
                    )?,
                    task,
                    text(p, "：")?,
                    string(m.get(c"content")?)?,
                ],
            )?],
        )?;
        count += 1;
    }
    if reply.truthy()?
        && !str0(call(source, c"at", &[num(p, -1.)?])?.optional(c"content")?)?
            .equals(string(reply)?)?
    {
        push(parts, cat(p, &[text(p, "助手：")?, string(reply)?])?)?;
    }
    cat(p, &[text(p, "对话记录：\n")?, join(parts, "\n\n")?])
}
