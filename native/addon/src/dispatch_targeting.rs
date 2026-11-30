//! Synchronous targeting over live registry values. Rust owns selection,
//! bounded profiles and prompt assembly; no serialized snapshot of host state.
use crate::dispatch_targeting_prompt::{INTRO, RULES, ULTRA};
use crate::host_api::*;
use napi_derive::napi;

fn invoke<'a>(p: L<'a>, key: &std::ffi::CStr, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(key)?.call_plain(args)
}
fn whitespace<'a>(v: L<'a>, replacement: &str) -> Result<L<'a>> {
    let re = v
        .global()?
        .get(c"RegExp")?
        .construct(&[text(v, "\\s+")?, text(v, "g")?])?;
    call(v, c"replace", &[re, text(v, replacement)?])
}
fn compact<'a>(p: L<'a>, v: L<'a>, max: f64) -> Result<L<'a>> {
    let safe = invoke(p, c"sanitizePublicText", &[v, num(p, max * 2.)?])?;
    if !safe.truthy()? {
        return text(p, "");
    }
    call(
        call(whitespace(safe, " ")?, c"trim", &[])?,
        c"slice",
        &[num(p, 0.)?, num(p, max)?],
    )
}
fn role<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    if !r.truthy()? || !object(r)? {
        return text(p, "");
    }
    if r.get(c"rolePrompt")?.truthy()? {
        return compact(p, r.get(c"rolePrompt")?, 320.);
    }
    if r.get(c"agent")?.kind()? == sys::ValueType::napi_string {
        return compact(p, r.get(c"agent")?, 320.);
    }
    if r.get(c"agent")?.truthy()? && object(r.get(c"agent")?)? {
        let parts = array(p)?;
        for key in [c"role", c"description", c"name", c"label"] {
            let part = compact(p, r.get(c"agent")?.get(key)?, 320.)?;
            if part.truthy()? {
                call(parts, c"push", &[part])?;
            }
        }
        if parts.get(c"length")?.positive()? {
            return compact(p, call(parts, c"join", &[text(p, " · ")?])?, 320.);
        }
    }
    compact(p, r.get(c"label")?, 320.)
}
fn recent<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let state = if r.optional(c"taskState")?.truthy()? && object(r.get(c"taskState")?)? {
        r.get(c"taskState")?
    } else {
        fields(p, &[])?
    };
    let history = array(p)?;
    if state.get(c"goal")?.truthy()? {
        call(
            history,
            c"push",
            &[fields(
                p,
                &[
                    ("goal", state.get(c"goal")?),
                    ("taskId", fallback(state.get(c"taskId")?, V::Null)?),
                    ("phase", state.get(c"phase")?),
                    ("state", state.get(c"classifyState")?),
                    (
                        "attribution",
                        if state.get(c"taskIdentityPending")?.is_true()? {
                            text(p, "classifying")?
                        } else {
                            null(p)?
                        },
                    ),
                ],
            )?],
        )?;
    }
    if state.get(c"classifyHistory")?.is_array()? {
        let copy = array(p)?;
        state.get(c"classifyHistory")?.for_each(|v| {
            call(copy, c"push", &[v])?;
            Ok(())
        })?;
        call(copy, c"reverse", &[])?;
        copy.for_each(|v| {
            call(history, c"push", &[v])?;
            Ok(())
        })?;
    }
    let seen = p.global()?.get(c"Set")?.construct(&[])?;
    let out = array(p)?;
    history.for_each_while(|entry| {
        if !entry.truthy()? || !object(entry)? {
            return Ok(true);
        }
        let goal = compact(p, entry.get(c"goal")?, 120.)?;
        let id = call(
            string(fallback(entry.get(c"taskId")?, V::from(""))?)?,
            c"trim",
            &[],
        )?;
        let key = if id.truthy()? {
            call(text(p, "id:")?, c"concat", &[id])?
        } else {
            let normalized = call(
                call(goal, c"normalize", &[text(p, "NFKC")?])?,
                c"toLowerCase",
                &[],
            )?;
            call(
                text(p, "legacy:")?,
                c"concat",
                &[whitespace(normalized, "")?],
            )?
        };
        if !goal.truthy()? || call(seen, c"has", &[key])?.truthy()? {
            return Ok(true);
        }
        call(seen, c"add", &[key])?;
        let item = fields(
            p,
            &[(
                "task",
                invoke(p, c"labelWithCode", &[entry.get(c"taskId")?, goal])?,
            )],
        )?;
        let phase = compact(p, entry.get(c"phase")?, 40.)?;
        let state = compact(p, entry.get(c"state")?, 24.)?;
        if phase.truthy()? {
            item.set(c"phase", phase)?;
        }
        if state.truthy()? {
            item.set(c"state", state)?;
        }
        if entry.get(c"attribution")?.is_string("classifying")? {
            item.set(c"attribution", text(p, "classifying")?)?;
        }
        call(out, c"push", &[item])?;
        Ok(out.get(c"length")?.number()? < 4.)
    })?;
    Ok(out)
}
fn routing<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let pending = if a[1].undefined()? {
        a[0].optional(c"taskState")?.optional(c"pendingUserInput")?
    } else {
        a[1]
    };
    if pending.truthy()? && !pending.get(c"resolved")?.is_true()? {
        return text(p, "waiting_user");
    }
    let state = call(
        call(
            string(fallback(
                a[0].optional(c"taskState")?.optional(c"classifyState")?,
                V::from(""),
            )?)?,
            c"trim",
            &[],
        )?,
        c"toUpperCase",
        &[],
    )?;
    // Preserve the original ordinary object's property lookup semantics too.
    let table = fields(
        p,
        &[
            ("W", text(p, "waiting_user")?),
            ("P", text(p, "processing")?),
            ("C", text(p, "processing")?),
            ("B", text(p, "background")?),
            ("E", text(p, "error")?),
            ("D", text(p, "ready")?),
        ],
    )?;
    fallback(table.get_key(state)?, V::from("unknown"))
}
fn targets<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = s.get(c"deps")?;
    let p = s.get(c"ports")?;
    let records = d.get(c"records")?;
    let from = call(records, c"get", &[a[0]])?;
    if !from.truthy()? || !from.get(c"dirId")?.truthy()? {
        return array(s);
    }
    let commander = from.get(c"type")?.is_string("commander")?;
    // Spread and each filter complete before the next filter/map starts.
    let mut rows = Vec::new();
    call(records, c"values", &[])?.for_each(|v| {
        rows.push(v);
        Ok(())
    })?;
    for stage in 0..5 {
        let mut next = Vec::new();
        for r in rows {
            let keep = match stage {
                0 => !r.get(c"id")?.equals(a[0])?,
                1 => {
                    !r.get(c"type")?.is_string("aux")?
                        && !r.get(c"type")?.is_string("gateway")?
                        && !r.get(c"type")?.is_string("commander")?
                }
                2 => !r.get(c"taskExecutionSlot")?.is_true()?,
                3 => r.get(c"dirId")?.equals(from.get(c"dirId")?)?,
                _ => !invoke(p, c"dispatchIsTerminalGateway", &[records, r])?.truthy()?,
            };
            if keep {
                next.push(r);
            }
        }
        rows = next;
    }
    let out = array(s)?;
    for r in rows.into_iter().take(30) {
        let chat = call(d.get(c"chatSessions")?, c"get", &[r.get(c"id")?])?;
        let busy = invoke(d, c"isTargetBusy", &[r.get(c"id")?])?.truthy()?;
        let target = fields(
            s,
            &[
                ("id", r.get(c"id")?),
                ("label", fallback(r.get(c"label")?, V::from(""))?),
                ("cli", fallback(r.get(c"cli")?, V::from("claude"))?),
                ("kind", fallback(r.get(c"kind")?, V::from("terminal"))?),
            ],
        )?;
        let active = if commander {
            flag(s, busy)?
        } else if chat.truthy()? {
            if chat.get(c"clients")?.get(c"size")?.explicit_number()? > 0. {
                flag(s, true)?
            } else {
                chat.get(c"isStreaming")?
            }
        } else {
            flag(s, false)?
        };
        target.set(c"active", active)?;
        let bound = if r.get(c"taskBoundTaskId")?.kind()? == sys::ValueType::napi_string
            && r.get(c"taskBoundTaskId")?.truthy()?
        {
            r.get(c"taskBoundTaskId")?
        } else {
            text(s, "")?
        };
        if bound.truthy()? {
            target.set(c"taskBoundTaskId", bound)?;
            if d.get(c"boundTaskTitleFor")?.truthy()? {
                let title = compact(p, invoke(d, c"boundTaskTitleFor", &[bound])?, 120.)?;
                if title.truthy()? {
                    target.set(c"boundTaskTitle", title)?;
                }
            }
        }
        if commander {
            target.set(c"role", role(p, &mut [r])?)?;
            target.set(c"recentTasks", recent(p, &mut [r])?)?;
            target.set(
                c"load",
                text(s, if busy { "running" } else { "available" })?,
            )?;
            let pending = if d.get(c"pendingUserInput")?.truthy()? {
                let v = invoke(d, c"pendingUserInput", &[r.get(c"id")?])?;
                if v.nullish()? {
                    null(s)?
                } else {
                    v
                }
            } else {
                undef(s)?
            };
            target.set(c"routingState", routing(p, &mut [r, pending])?)?;
        }
        call(out, c"push", &[target])?;
    }
    Ok(out)
}
fn hint<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let t = targets(s, a)?;
    if !t.get(c"length")?.positive()? {
        return text(s, "No dispatchable target session in the current directory");
    }
    call(
        text(s, "Available target sessions: ")?,
        c"concat",
        &[json_call(s, c"stringify", t)?],
    )
}
fn prompt<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let t = targets(s, a)?;
    if !t.get(c"length")?.positive()? {
        return text(s, "");
    }
    let current = call(s.get(c"deps")?.get(c"records")?, c"get", &[a[0]])?;
    if !current.optional(c"type")?.is_string("commander")? {
        return text(s, "");
    }
    let ultra = invoke(
        s.get(c"ports")?,
        c"nameOf",
        &[fallback(current.optional(c"cli")?, V::from("claude"))?],
    )?
    .is_string("claude")?
        && (current.optional(c"claudeWorkflow")?.is_true()?
            || current.optional(c"effort")?.is_string("ultracode")?);
    let lines = array(s)?;
    for line in INTRO {
        call(lines, c"push", &[text(s, line)?])?;
    }
    if ultra {
        call(lines, c"push", &[text(s, ULTRA)?])?;
    }
    for line in RULES {
        call(lines, c"push", &[text(s, line)?])?;
    }
    call(
        lines,
        c"push",
        &[
            call(
                text(s, "Available target sessions: ")?,
                c"concat",
                &[json_call(s, c"stringify", t)?],
            )?,
            text(s, "[MultiCC Commander routing end]")?,
            text(s, "")?,
        ],
    )?;
    call(lines, c"join", &[text(s, "\n")?])
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(a[0])?;
    // Destructuring captures the dependencies once; the registries remain live.
    let d = fields(p, &[])?;
    for key in [
        c"records",
        c"chatSessions",
        c"normalizeEffort",
        c"isTargetBusy",
        c"boundTaskTitleFor",
        c"pendingUserInput",
    ] {
        d.set(key, input.get(key)?)?;
    }
    let records = d.get(c"records")?;
    if !records.truthy()? || !callable(records.get(c"get")?)? || !callable(records.get(c"values")?)?
    {
        return Err(
            p.type_error("[dispatch-targeting] records must be a map-like session registry")
        );
    }
    let chats = d.get(c"chatSessions")?;
    if !chats.truthy()? || !callable(chats.get(c"get")?)? {
        return Err(p.type_error("[dispatch-targeting] chatSessions must be map-like"));
    }
    for key in [c"normalizeEffort", c"isTargetBusy"] {
        if !callable(d.get(key)?)? {
            return Err(p.type_error(&format!(
                "[dispatch-targeting] {} must be a function",
                key.to_string_lossy()
            )));
        }
    }
    let title = d.get(c"boundTaskTitleFor")?;
    if !title.nullish()? && !callable(title)? {
        return Err(p.type_error("[dispatch-targeting] boundTaskTitleFor must be a function"));
    }
    methods(
        fields(p, &[("deps", d), ("ports", p)])?,
        &[
            ("dispatchableSessionsFor", 1, targets),
            ("dispatchTargetHintFor", 1, hint),
            ("buildDispatchContextPrompt", 1, prompt),
        ],
    )
}
#[napi]
pub fn dispatch_targeting_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("createDispatchTargeting", 0, 1, create),
            ("roleSummaryFor", 1, 1, role),
            ("recentTasksFor", 1, 1, recent),
            ("routingStateFor", 1, 2, routing),
        ],
    )?
    .raw())
}
