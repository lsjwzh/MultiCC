//! Gateway policy over live N-API values. Host callbacks retain Map/WS/SDK
//! identity; every admission, continuation, rollback boundary and receipt is
//! owned here. No executable JavaScript is generated or evaluated.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
#[path = "gateway_host_prompt.rs"]
mod prompts;
const GATEWAY: &str = "__gateway__";
const VOICE: &str = "__voice_router__";
fn dep<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"deps")?.get(k)?.call_plain(a)
}
fn port<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"ports")?.get(k)?.call_plain(a)
}
fn registry<'a>(s: L<'a>, k: &CStr, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"deps")?.get(k)?, c"get", &[id])
}
fn warn<'a>(s: L<'a>, event: &str, data: L<'a>) -> Result<L<'a>> {
    call(
        s.get(c"deps")?.get(c"logger")?,
        c"warn",
        &[text(s, event)?, data],
    )
}
fn clock(s: L<'_>) -> Result<L<'_>> {
    call(s.global()?.get(c"Date")?, c"now", &[])
}
fn or<'a>(a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    Ok(if a.truthy()? { a } else { b })
}
fn str0(v: L<'_>) -> Result<L<'_>> {
    string(fallback(v, V::from(""))?)
}
fn concat<'a>(s: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    call(text(s, "")?, c"concat", a)
}
fn terminal(v: L<'_>) -> Result<bool> {
    for x in ["completed", "failed", "interrupted", "cancelled"] {
        if v.is_string(x)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn regex<'a>(s: L<'a>, pattern: &str, flags: &str) -> Result<L<'a>> {
    s.global()?
        .get(c"RegExp")?
        .construct(&[text(s, pattern)?, text(s, flags)?])
}
fn mention(v: L<'_>) -> Result<L<'_>> {
    let v = call(
        call(str0(v)?, c"normalize", &[text(v, "NFKC")?])?,
        c"toLowerCase",
        &[],
    )?;
    call(
        v,
        c"replace",
        &[regex(v, r"[^\p{L}\p{N}]+", "gu")?, text(v, "")?],
    )
}
fn addressable<'a>(s: L<'a>, query: L<'a>) -> Result<Vec<L<'a>>> {
    let mut rows = Vec::new();
    call(s.get(c"deps")?.get(c"persistedSessions")?, c"values", &[])?.for_each(|r| {
        rows.push(r);
        Ok(())
    })?;
    let mut filtered = Vec::new();
    for r in rows {
        let t = r.get(c"type")?;
        if !t.is_string("aux")? && !t.is_string("gateway")? && !t.is_string("commander")? {
            filtered.push(r);
        }
    }
    let mut candidates = Vec::new();
    for r in filtered {
        if !r.get(c"taskExecutionSlot")?.is_true()? {
            candidates.push(r);
        }
    }
    let mut scored = Vec::new();
    for r in candidates {
        let q = mention(query)?;
        let mut score = 0;
        if q.truthy()? {
            let dir = if r.get(c"dirId")?.truthy()? {
                registry(s, c"directories", r.get(c"dirId")?)?
            } else {
                null(s)?
            };
            let label = if dir.truthy()? {
                or(dir.get(c"label")?, dir.get(c"name")?)?
            } else {
                dir
            };
            for (v, n) in [
                (r.get(c"id")?, 400),
                (r.get(c"label")?, 300),
                (r.get(c"dirId")?, 200),
                (label, 100),
            ] {
                let key = mention(v)?;
                if key.get(c"length")?.number()? >= 2. && call(q, c"includes", &[key])?.truthy()? {
                    score = n;
                    break;
                }
            }
        }
        scored.push((score, r));
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(scored.into_iter().take(30).map(|v| v.1).collect())
}
fn prompt<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let voice = with_default(a[1], text(s, GATEWAY)?)?.is_string(VOICE)?;
    let rows = array(s)?;
    for r in addressable(s, if voice { a[0] } else { text(s, "")? })? {
        let row = fields(s, &[])?;
        if voice {
            let dir = if r.get(c"dirId")?.truthy()? {
                registry(s, c"directories", r.get(c"dirId")?)?
            } else {
                null(s)?
            };
            row.set(c"id", r.get(c"id")?)?;
            row.set(c"label", fallback(r.get(c"label")?, V::from(""))?)?;
            row.set(c"type", fallback(r.get(c"type")?, V::from("worker"))?)?;
            row.set(
                c"fleet",
                fallback(
                    if dir.truthy()? {
                        or(dir.get(c"label")?, dir.get(c"name")?)?
                    } else {
                        dir
                    },
                    V::from(""),
                )?,
            )?;
            row.set(c"dirId", fallback(r.get(c"dirId")?, V::from(""))?)?;
        } else {
            if r.get(c"dirId")?.truthy()? {
                let label = registry(s, c"directories", r.get(c"dirId")?)?.optional(c"label")?;
                let label = if label.truthy()? {
                    label
                } else {
                    registry(s, c"directories", r.get(c"dirId")?)?.optional(c"name")?
                };
                row.set(c"fleet", fallback(label, V::from(""))?)?;
                row.set(c"dirId", r.get(c"dirId")?)?;
            }
            row.set(c"id", r.get(c"id")?)?;
            row.set(c"label", fallback(r.get(c"label")?, V::from(""))?)?;
        }
        row.set(c"cli", fallback(r.get(c"cli")?, V::from("claude"))?)?;
        row.set(c"kind", fallback(r.get(c"kind")?, V::from("terminal"))?)?;
        row.set(c"cwd", dep(s, c"cwdForSession", &[r])?)?;
        row.set(
            c"active",
            flag(s, dep(s, c"isTargetBusy", &[r.get(c"id")?])?.truthy()?)?,
        )?;
        row.set(c"routingState", port(s, c"routingStateFor", &[r])?)?;
        row.set(c"recentTasks", port(s, c"recentTasksFor", &[r])?)?;
        call(rows, c"push", &[row])?;
    }
    let lines = array(s)?;
    for line in if voice {
        prompts::VOICE
    } else {
        prompts::WECHAT
    } {
        call(lines, c"push", &[text(s, line)?])?;
    }
    call(
        lines,
        c"push",
        &[
            concat(
                s,
                &[
                    text(
                        s,
                        if voice {
                            "Realtime snapshot of currently visible sessions: "
                        } else {
                            "Currently visible sessions: "
                        },
                    )?,
                    json_call(s, c"stringify", rows)?,
                ],
            )?,
            text(
                s,
                if voice {
                    "[Voice router system prompt end]"
                } else {
                    "[Gateway system prompt end]"
                },
            )?,
            text(s, "")?,
            a[0],
        ],
    )?;
    call(lines, c"join", &[text(s, "\n")?])
}
fn validate<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let from = with_default(a[1], null(s)?)?;
    let allow = with_default(a[2], flag(s, false)?)?;
    let hint = if from.truthy()? {
        concat(
            s,
            &[text(s, "; ")?, dep(s, c"dispatchTargetHintFor", &[from])?],
        )?
    } else {
        text(s, "")?
    };
    let v = call(call(str0(a[0])?, c"trim", &[])?, c"toLowerCase", &[])?;
    let placeholder = !v.truthy()?
        || call(
            regex(
                s,
                r"^(\.{2,}|…+|xxx|yyy|zzz|sid|session[-_ ]?id|target[-_ ]?id|worker[-_ ]?\d*)$",
                "i",
            )?,
            c"test",
            &[v],
        )?
        .truthy()?
        || call(v, c"includes", &[text(s, "<")?])?.truthy()?
        || call(v, c"includes", &[text(s, ">")?])?.truthy()?;
    let err = if placeholder {
        concat(s,&[text(s,"\"")?,a[0],text(s,"\" is a placeholder, not a real session id; pick a real id from the available target sessions")?,hint])?
    } else {
        let rec = registry(s, c"persistedSessions", a[0])?;
        if !rec.truthy()? {
            concat(
                s,
                &[
                    text(s, "Target session \"")?,
                    a[0],
                    text(s, "\" does not exist")?,
                    hint,
                ],
            )?
        } else if rec.get(c"type")?.is_string("aux")? || rec.get(c"type")?.is_string("gateway")? {
            concat(
                s,
                &[
                    text(s, "Cannot dispatch a task to the system session \"")?,
                    a[0],
                    text(s, "\"")?,
                ],
            )?
        } else if rec.get(c"type")?.is_string("commander")? && !allow.truthy()? {
            concat(
                s,
                &[
                    text(s, "Cannot dispatch a task to the Commander session \"")?,
                    a[0],
                    text(
                        s,
                        "\"; only task-board auto-routing may enter the command queue",
                    )?,
                ],
            )?
        } else {
            return fields(s, &[("ok", flag(s, true)?), ("rec", rec)]);
        }
    };
    fields(s, &[("ok", flag(s, false)?), ("error", err)])
}
fn persist_failure<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let e = a[0];
    let msg = if e.truthy()? && e.get(c"message")?.truthy()? {
        e.get(c"message")?
    } else {
        string(e)?
    };
    warn(
        s.get(c"host")?,
        "gateway_chat_message_persist_failed",
        fields(s, &[("sessionId", s.get(c"id")?), ("message", msg)])?,
    )
}
fn push<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[1])?;
    let persist = with_default(opts.get(c"persist")?, flag(s, true)?)?;
    let id = with_default(opts.get(c"sessionId")?, text(s, GATEWAY)?)?;
    if !a[0].truthy()? {
        return undef(s);
    }
    if persist.truthy()? {
        let owner = fields(s, &[("host", s), ("id", id)])?;
        let result = (|| -> Result<L<'_>> {
            let pending = dep(
                s,
                c"appendChatMessage",
                &[
                    id,
                    fields(
                        s,
                        &[
                            ("role", text(s, "assistant")?),
                            ("content", a[0]),
                            ("ts", clock(s)?),
                        ],
                    )?,
                ],
            )?;
            if pending.truthy()? && callable(pending.get(c"then")?)? {
                call(
                    pending,
                    c"then",
                    &[
                        function(owner, "saved", 1, 1, |o, a| {
                            if a[0].equals(flag(o, false)?)? {
                                warn(
                                    o.get(c"host")?,
                                    "gateway_chat_message_not_persisted",
                                    fields(o, &[("sessionId", o.get(c"id")?)])?,
                                )?;
                            }
                            undef(o)
                        })?,
                        function(owner, "failed", 1, 1, persist_failure)?,
                    ],
                )?;
            }
            undef(s)
        })();
        if let Err(e) = result {
            let cause = match s.exception_value()? {
                Some(v) => v,
                None => error_value(s, &e.reason)?,
            };
            persist_failure(owner, &mut [cause])?;
        }
    }
    let content = array(s)?;
    call(
        content,
        c"push",
        &[fields(s, &[("type", text(s, "text")?), ("text", a[0])])?],
    )?;
    dep(
        s,
        c"chatBroadcast",
        &[
            id,
            fields(
                s,
                &[
                    ("type", text(s, "assistant")?),
                    ("message", fields(s, &[("content", content)])?),
                ],
            )?,
        ],
    )?;
    dep(
        s,
        c"chatBroadcast",
        &[
            id,
            fields(
                s,
                &[("type", text(s, "result")?), ("total_cost_usd", null(s)?)],
            )?,
        ],
    )?;
    undef(s)
}
fn emit<'a>(s: L<'a>, id: L<'a>, turn: L<'a>, request: L<'a>, f: L<'a>) -> Result<L<'a>> {
    let key = concat(s, &[id, text(s, "\0")?, turn, text(s, "\0")?, request])?;
    let seen = s.get(c"seen")?;
    if call(seen, c"has", &[key])?.truthy()? {
        return undef(s);
    }
    if seen.get(c"size")?.number()? >= 256. {
        let first = call(call(seen, c"values", &[])?, c"next", &[])?.get(c"value")?;
        call(seen, c"delete", &[first])?;
    }
    call(seen, c"add", &[key])?;
    let mut outcome = f.get(c"outcome")?;
    let mut valid = false;
    for v in [
        "no_dispatch",
        "admitted",
        "rejected",
        "failed",
        "cancelled",
        "unknown",
    ] {
        valid |= outcome.is_string(v)?;
    }
    if !valid {
        outcome = text(s, "unknown")?;
    }
    let mut public = fallback(f.get(c"error")?, V::Null)?;
    if outcome.is_string("admitted")?
        && !call(str0(f.get(c"operationId")?)?, c"trim", &[])?.truthy()?
    {
        outcome = text(s, "failed")?;
        public = fields(
            s,
            &[
                ("code", text(s, "operation_id_missing")?),
                ("retryable", flag(s, true)?),
                (
                    "publicMessage",
                    text(s, "任务提交结果不完整，请稍后重试。")?,
                ),
            ],
        )?;
    }
    let private = array(s)?;
    call(private, c"push", &[id, turn, request])?;
    if f.get(c"privateValues")?.is_array()? {
        f.get(c"privateValues")?.for_each(|v| {
            call(private, c"push", &[v])?;
            Ok(())
        })?;
    }
    let options = fields(s, &[("privateValues", private)])?;
    let speech = port(s, c"sanitizeVoiceSpeech", &[f.get(c"speechText")?, options])?;
    let error = if public.truthy()? && object(public)? {
        fields(
            s,
            &[
                (
                    "code",
                    string(fallback(
                        public.get(c"code")?,
                        V::from("voice_admission_failed"),
                    )?)?,
                ),
                ("retryable", flag(s, public.get(c"retryable")?.is_true()?)?),
                (
                    "publicMessage",
                    fallback(
                        port(
                            s,
                            c"sanitizeVoiceSpeech",
                            &[public.get(c"publicMessage")?, options],
                        )?,
                        V::from("这条语音任务没有提交成功。"),
                    )?,
                ),
            ],
        )?
    } else {
        null(s)?
    };
    let admitted = outcome.is_string("admitted")?;
    dep(
        s,
        c"chatBroadcast",
        &[
            id,
            fields(
                s,
                &[
                    ("type", text(s, "voice_admission")?),
                    ("version", num(s, 1.)?),
                    ("requestId", str0(request)?),
                    ("turnId", str0(turn)?),
                    ("outcome", outcome),
                    (
                        "operationId",
                        if admitted {
                            fallback(str0(f.get(c"operationId")?)?, V::Null)?
                        } else {
                            null(s)?
                        },
                    ),
                    ("duplicate", flag(s, f.get(c"duplicate")?.is_true()?)?),
                    (
                        "queueStatus",
                        if admitted {
                            fallback(str0(f.get(c"queueStatus")?)?, V::Null)?
                        } else {
                            null(s)?
                        },
                    ),
                    ("speechText", speech),
                    ("error", error),
                ],
            )?,
        ],
    )?;
    undef(s)
}
fn record<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let f = default_object(a[0])?;
    if !f.get(c"callerSessionId")?.is_string(VOICE)? {
        return undef(s);
    }
    let explicit =
        !f.get(c"callerTurnId")?.undefined()? || !f.get(c"callerRequestId")?.undefined()?;
    let turn = if explicit {
        fields(
            s,
            &[
                ("turnId", str0(f.get(c"callerTurnId")?)?),
                ("requestId", str0(f.get(c"callerRequestId")?)?),
            ],
        )?
    } else {
        registry(s, c"chatSessions", text(s, VOICE)?)?.optional(c"_activeTurn")?
    };
    if !turn.optional(c"turnId")?.truthy()? || !turn.optional(c"requestId")?.truthy()? {
        if explicit {
            warn(
                s,
                "voice_admission_correlation_unresolved",
                fields(
                    s,
                    &[
                        ("operationId", fallback(f.get(c"operationId")?, V::Null)?),
                        ("hasTurnId", flag(s, turn.optional(c"turnId")?.truthy()?)?),
                        (
                            "hasRequestId",
                            flag(s, turn.optional(c"requestId")?.truthy()?)?,
                        ),
                    ],
                )?,
            )?;
        }
        return undef(s);
    }
    let target = registry(s, c"persistedSessions", f.get(c"targetSessionId")?)?;
    let private = array(s)?;
    call(
        private,
        c"push",
        &[
            f.get(c"targetSessionId")?,
            if target.truthy()? {
                dep(s, c"cwdForSession", &[target])?
            } else {
                text(s, "")?
            },
        ],
    )?;
    emit(
        s,
        text(s, VOICE)?,
        turn.get(c"turnId")?,
        fallback(turn.get(c"requestId")?, V::from(""))?,
        fields(
            s,
            &[
                ("outcome", text(s, "admitted")?),
                ("operationId", f.get(c"operationId")?),
                ("duplicate", flag(s, f.get(c"duplicate")?.is_true()?)?),
                (
                    "queueStatus",
                    fallback(f.get(c"status")?, V::from("admitted"))?,
                ),
                ("speechText", text(s, "任务已提交，完成后结果会发回这里。")?),
                ("privateValues", private),
            ],
        )?,
    )
}
fn turn_complete<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = with_default(a[1], text(s, GATEWAY)?)?;
    if !id.is_string(VOICE)? {
        return undef(s);
    }
    let private = array(s)?;
    for r in addressable(s, text(s, "")?)? {
        call(
            private,
            c"push",
            &[r.get(c"id")?, dep(s, c"cwdForSession", &[r])?],
        )?;
    }
    emit(
        s,
        id,
        with_default(a[2], text(s, "")?)?,
        with_default(a[3], text(s, "")?)?,
        fields(
            s,
            &[
                ("outcome", text(s, "no_dispatch")?),
                ("speechText", call(str0(a[0])?, c"trim", &[])?),
                ("privateValues", private),
            ],
        )?,
    )
}
fn pending<'a>(s: L<'a>, dispatcher: L<'a>, id: L<'a>, target: Option<L<'a>>) -> Result<L<'a>> {
    if !dispatcher.truthy()? {
        return num(s, 0.);
    }
    let cs = registry(s, c"chatSessions", dispatcher)?;
    if !cs.truthy()? || !cs.get(c"currentTask")?.truthy()? {
        return num(s, 0.);
    }
    let task = cs.get(c"currentTask")?;
    if let Some(target) = target {
        let list = or(task.get(c"pendingDispatches")?, array(s)?)?;
        task.set(c"pendingDispatches", list)?;
        let mut found = false;
        list.for_each_while(|r| {
            found = r.get(c"dispatchId")?.equals(id)?;
            Ok(!found)
        })?;
        if found {
            return undef(s);
        }
        call(
            list,
            c"push",
            &[fields(
                s,
                &[
                    ("dispatchId", id),
                    ("targetId", target),
                    ("sentAt", clock(s)?),
                ],
            )?],
        )?;
        if !task.get(c"phase")?.is_string("done")? {
            task.set(c"phase", text(s, "awaiting_workers")?)?;
        }
        dep(s, c"getSetSessionStatus", &[])?
            .call_plain(&[dispatcher, fields(s, &[("status", text(s, "waiting")?)])?])?;
        undef(s)
    } else {
        let list = task.get(c"pendingDispatches")?;
        if !list.truthy()? {
            return num(s, 0.);
        }
        let before = list.get(c"length")?.number()?;
        let out = array(s)?;
        list.for_each(|r| {
            if !r.get(c"dispatchId")?.equals(id)? {
                call(out, c"push", &[r])?;
            }
            Ok(())
        })?;
        task.set(c"pendingDispatches", out)?;
        let remaining = out.get(c"length")?.number()?;
        if remaining == 0. && task.get(c"phase")?.is_string("awaiting_workers")? {
            task.set(c"phase", text(s, "implementing")?)?;
        }
        num(s, before - remaining)
    }
}
fn cancel<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let runs = s.get(c"runs")?;
    let run = call(runs, c"get", &[a[0]])?;
    if !run.truthy()? {
        return flag(s, false);
    }
    call(runs, c"delete", &[a[0]])?;
    if run.get(c"replyTo")?.truthy()? {
        pending(s, run.get(c"replyTo")?, a[0], None)?;
    }
    flag(s, true)
}
fn dispatch_validate(o: L<'_>) -> Result<L<'_>> {
    let opts = o.get(c"opts")?;
    validate(
        o.get(c"host")?,
        &mut [
            o.get(c"target")?,
            fallback(opts.get(c"replyTo")?, V::Null)?,
            flag(
                o,
                opts.get(c"allowCommander")?.is_true()?
                    && opts.get(c"queueIfBusy")?.is_true()?
                    && opts.get(c"requireIdle")?.equals(flag(o, false)?)?,
            )?,
        ],
    )
}
fn dispatch<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let opts = default_object(a[2])?;
        let o = fields(
            s,
            &[
                ("host", s),
                ("target", a[0]),
                ("message", a[1]),
                ("opts", opts),
            ],
        )?;
        let v = dispatch_validate(o)?;
        o.set(c"validation", v)?;
        if !v.get(c"ok")?.truthy()? {
            let m = call(a[0], c"match", &[regex(s, r"-ultra-(\d{2})$", "")?])?;
            if m.truthy()? && opts.get(c"replyTo")?.truthy()? {
                let dispatcher = registry(s, c"persistedSessions", opts.get(c"replyTo")?)?;
                if dispatcher.truthy()?
                    && port(
                        s,
                        c"nameOf",
                        &[fallback(dispatcher.optional(c"cli")?, V::from("claude"))?],
                    )?
                    .is_string("claude")?
                    && (dispatcher.optional(c"claudeWorkflow")?.is_true()?
                        || dispatcher.optional(c"effort")?.is_string("ultracode")?)
                {
                    let dir = registry(s, c"directories", dispatcher.get(c"dirId")?)?;
                    if dir.truthy()? {
                        let n = s
                            .global()?
                            .get(c"parseInt")?
                            .call_plain(&[m.get_key(text(s, "1")?)?, num(s, 10.)?])?;
                        let config=fields(s,&[("dir",dir),("cli",fallback(dispatcher.get(c"cli")?,V::from("claude"))?),("kind",text(s,"chat")?),("label",concat(s,&[text(s,"⚡ Ultra Worker ")?,string(n)?])?),("id",a[0]),("ephemeral",flag(s,true)?),("model",fallback(dispatcher.get(c"model")?,V::Null)?),("provider",fallback(dispatcher.get(c"provider")?,V::from(""))?),("effort",text(s,"xhigh")?),("rolePrompt",text(s,"You are a MultiCC Ultracode worker. Execute only the self-contained subtask dispatched to you: sync the worktree first, then verify, commit, and merge back to the base branch where possible, and finish with a concise structured report of the changes, verification results, and risks.")?),("persistence",text(s,"bestEffort")?),("persistenceSource",text(s,"runtime.dispatch-worker-create")?)])?;
                        return then(
                            dep(s, c"getCreateSessionRecord", &[])?.call_plain(&[config])?,
                            o,
                            |o, a| {
                                if a[0].get(c"ok")?.truthy()? {
                                    o.set(c"validation", dispatch_validate(o)?)?;
                                }
                                dispatch_target(o)
                            },
                        );
                    }
                }
            }
        }
        dispatch_target(o)
    })
}
fn dispatch_target(o: L<'_>) -> Result<L<'_>> {
    let s = o.get(c"host")?;
    let v = o.get(c"validation")?;
    if !v.get(c"ok")?.truthy()? {
        let out = fields(s, &[("ok", flag(s, false)?)])?;
        if v.get(c"code")?.truthy()? {
            out.set(c"code", v.get(c"code")?)?;
        }
        out.set(c"error", v.get(c"error")?)?;
        return Ok(out);
    }
    let rec = v.get(c"rec")?;
    o.set(c"record", rec)?;
    let ctx = dep(s, c"getTaskContextHost", &[])?;
    let target = o.get(c"target")?;
    let opts = o.get(c"opts")?;
    if rec.get(c"kind")?.is_string("chat")? {
        let requires = ctx.get(c"requiresTaskShell")?;
        if !requires.nullish()? && requires.call(ctx, &[target])?.truthy()? {
            if !opts.get(c"taskShellReceiptId")?.truthy()? {
                return call(
                    ctx,
                    c"dispatchTaskShell",
                    &[target, o.get(c"message")?, opts],
                );
            }
            let rejected = call(ctx, c"guardAdmission", &[target, o.get(c"message")?, opts])?;
            if rejected.optional(c"ok")?.equals(flag(s, false)?)? {
                let out = spread(rejected)?;
                out.set(c"retryable", flag(s, false)?)?;
                return Ok(out);
            }
        }
        o.set(c"chatId", target)?;
        return admit(o);
    }
    let config = fields(
        s,
        &[
            ("dir", registry(s, c"directories", rec.get(c"dirId")?)?),
            ("cli", fallback(rec.get(c"cli")?, V::from("claude"))?),
            ("kind", text(s, "chat")?),
            (
                "label",
                concat(s, &[or(rec.get(c"label")?, target)?, text(s, " (gw)")?])?,
            ),
            ("id", concat(s, &[target, text(s, "-gw-chat")?])?),
            ("ephemeral", flag(s, true)?),
            ("persistence", text(s, "bestEffort")?),
            ("persistenceSource", text(s, "runtime.gateway-chat-create")?),
        ],
    )?;
    then(
        dep(s, c"getCreateSessionRecord", &[])?.call_plain(&[config])?,
        o,
        |o, a| {
            if !a[0].get(c"ok")?.truthy()? {
                return fields(
                    o,
                    &[
                        ("ok", flag(o, false)?),
                        (
                            "error",
                            concat(o, &[text(o, "创建临时 chat 失败：")?, a[0].get(c"error")?])?,
                        ),
                    ],
                );
            }
            o.set(c"chatId", a[0].get(c"id")?)?;
            admit(o)
        },
    )
}
fn admit(o: L<'_>) -> Result<L<'_>> {
    let s = o.get(c"host")?;
    let opts = o.get(c"opts")?;
    let chat = o.get(c"chatId")?;
    if opts.get(c"requireIdle")?.truthy()? && dep(s, c"isTargetBusy", &[chat])?.truthy()? {
        return fields(
            s,
            &[
                ("ok", flag(s, false)?),
                ("error", text(s, "target_busy")?),
                ("code", text(s, "target_busy")?),
                ("chatId", chat),
            ],
        );
    }
    let owner = opts.get(c"ownerSessionId")?;
    let owner = if owner.truthy()? {
        owner
    } else {
        fallback(opts.get(c"replyTo")?, V::from(GATEWAY))?
    };
    o.set(c"owner", owner)?;
    let runtime = dep(s, c"getOrchestrationRuntime", &[])?;
    o.set(c"runtime", runtime)?;
    // Resolve the admission receiver before evaluating its spec, like JS.
    let receiver = dep(s, c"getOrchestrationRuntime", &[])?;
    let method = receiver.get(c"admitDispatch")?;
    let idempotency = fallback(opts.get(c"idempotencyKey")?, V::Null)?;
    let operation = fallback(opts.get(c"operationId")?, V::Undefined)?;
    let spec = fields(
        s,
        &[
            ("targetId", o.get(c"target")?),
            (
                "targetLabel",
                fallback(o.get(c"record")?.get(c"label")?, V::from(""))?,
            ),
            ("chatId", chat),
            ("message", o.get(c"message")?),
            ("replyTo", fallback(opts.get(c"replyTo")?, V::Null)?),
            (
                "gateway",
                flag(
                    s,
                    !opts.get(c"replyTo")?.truthy()?
                        && !opts.get(c"oneWay")?.truthy()?
                        && !opts.get(c"remoteMaster")?.truthy()?,
                )?,
            ),
            ("oneWay", flag(s, opts.get(c"oneWay")?.truthy()?)?),
        ],
    )?;
    let remote = opts.get(c"remoteMaster")?;
    if remote.truthy()? {
        spec.set(c"remoteMasterMachineId", remote.get(c"machineId")?)?;
        spec.set(c"remoteMasterGrantId", remote.get(c"grantId")?)?;
        spec.set(
            c"remoteMasterName",
            fallback(remote.get(c"name")?, V::from(""))?,
        )?;
        spec.set(
            c"remoteMasterSessionId",
            fallback(remote.get(c"ownerSessionId")?, V::from(""))?,
        )?;
    }
    spec.spread_from(call(
        dep(s, c"getTaskContextHost", &[])?,
        c"dispatchSpec",
        &[opts],
    )?)?;
    let input = fields(
        s,
        &[
            ("ownerSessionId", owner),
            ("resultSessionId", owner),
            ("idempotencyKey", idempotency),
            ("operationId", operation),
            ("spec", spec),
        ],
    )?;
    then(method.call(receiver, &[input])?, o, admitted)
}
fn admitted<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = o.get(c"host")?;
    let admission = a[0];
    let id = admission.get(c"id")?;
    let opts = o.get(c"opts")?;
    o.set(c"admitted", admission)?;
    o.set(c"id", id)?;
    call(
        s.get(c"runs")?,
        c"set",
        &[
            id,
            fields(
                s,
                &[
                    ("targetId", o.get(c"target")?),
                    ("chatSessionId", o.get(c"chatId")?),
                    ("replyTo", fallback(opts.get(c"replyTo")?, V::Null)?),
                    ("ownerSessionId", o.get(c"owner")?),
                    ("createdAt", admission.get(c"createdAt")?),
                ],
            )?,
        ],
    )?;
    if opts.get(c"replyTo")?.truthy()?
        && opts.get(c"resultMode")?.is_string("sync")?
        && !terminal(admission.get(c"status")?)?
    {
        pending(s, opts.get(c"replyTo")?, id, Some(o.get(c"target")?))?;
    }
    o.set(
        c"wakeupError",
        fallback(admission.get(c"wakeupError")?, V::Null)?,
    )?;
    let tick = async_result(o, || call(o.get(c"runtime")?, c"tick", &[]))?;
    let tick = recover(tick, o, |o, a| {
        let message = a[0].optional(c"message")?;
        o.set(
            c"wakeupError",
            if message.truthy()? {
                message
            } else {
                string(a[0])?
            },
        )?;
        undef(o)
    })?;
    then(tick, o, |o, _| {
        let s = o.get(c"host")?;
        if o.get(c"wakeupError")?.truthy()? {
            warn(
                s,
                "dispatch_wakeup_deferred",
                fields(
                    s,
                    &[
                        ("operationId", o.get(c"id")?),
                        ("targetId", o.get(c"target")?),
                        ("error", o.get(c"wakeupError")?),
                    ],
                )?,
            )?;
        }
        o.set(c"queue", fields(o, &[("state", text(o, "unknown")?)])?)?;
        let schedule = async_result(o, || {
            call(
                dep(s, c"getOrchestrationRuntime", &[])?.get(c"sessionScheduler")?,
                c"status",
                &[o.get(c"chatId")?],
            )
        })?;
        let hint = then(schedule, o, queue_hint)?;
        let hint = recover(hint, o, |o, _| undef(o))?;
        then(hint, o, read_status)
    })
}
fn queue_hint<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let schedule = a[0];
    let entry = concat(
        o,
        &[text(o, "operation:")?, o.get(c"id")?, text(o, ":request")?],
    )?;
    let list = or(schedule.optional(c"queued")?, array(o)?)?;
    let mut queued = None;
    list.for_each_while(|r| {
        if r.get(c"entryId")?.equals(entry)? {
            queued = Some(r);
            Ok(false)
        } else {
            Ok(true)
        }
    })?;
    if let Some(r) = queued {
        o.set(
            c"queue",
            fields(
                o,
                &[
                    ("state", text(o, "queued")?),
                    ("position", r.get(c"position")?),
                    ("length", schedule.get(c"queued")?.get(c"length")?),
                ],
            )?,
        )?;
    } else if schedule.optional(c"active")?.truthy()? {
        let active = schedule.get(c"active")?;
        if active.get(c"entryId")?.equals(entry)? || active.get(c"deliveryId")?.equals(entry)? {
            o.set(c"queue", fields(o, &[("state", text(o, "started")?)])?)?;
        }
    }
    undef(o)
}
fn read_status<'a>(o: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    o.set(c"status", o.get(c"admitted")?.get(c"status")?)?;
    let read = async_result(o, || {
        let operations = o.get(c"runtime")?.get(c"operations")?;
        if operations.nullish()? {
            return undef(o);
        }
        let get = operations.get(c"get")?;
        if get.nullish()? {
            undef(o)
        } else {
            get.call(operations, &[o.get(c"id")?])
        }
    })?;
    let read = then(read, o, |o, a| {
        o.set(c"status", or(a[0].optional(c"status")?, o.get(c"status")?)?)?;
        if terminal(o.get(c"status")?)? {
            o.set(c"queue", fields(o, &[("state", text(o, "terminal")?)])?)?;
        }
        undef(o)
    })?;
    let read = recover(read, o, |o, _| undef(o))?;
    then(read, o, |o, _| {
        let out = fields(
            o,
            &[
                ("ok", flag(o, true)?),
                ("chatId", o.get(c"chatId")?),
                (
                    "taskId",
                    fallback(o.get(c"opts")?.get(c"taskId")?, V::Null)?,
                ),
                ("operationId", o.get(c"id")?),
                ("status", o.get(c"status")?),
                (
                    "duplicate",
                    flag(o, o.get(c"admitted")?.get(c"idempotent")?.truthy()?)?,
                ),
                ("queue", o.get(c"queue")?),
            ],
        )?;
        if o.get(c"wakeupError")?.truthy()? {
            out.set(c"wakeupError", o.get(c"wakeupError")?)?;
        }
        Ok(out)
    })
}
fn output(o: L<'_>) -> Result<L<'_>> {
    fallback(
        call(fallback(o.get(c"text")?, V::from(""))?, c"trim", &[])?,
        V::from("(this run produced no text output)"),
    )
}
fn finalize<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let run = call(s.get(c"runs")?, c"get", &[a[0]])?;
        call(s.get(c"runs")?, c"delete", &[a[0]])?;
        let o = fields(
            s,
            &[
                ("host", s),
                ("id", a[0]),
                ("name", a[1]),
                ("text", a[2]),
                ("run", run),
            ],
        )?;
        then(
            call(
                dep(s, c"getOrchestrationRuntime", &[])?.get(c"operations")?,
                c"get",
                &[a[0]],
            )?,
            o,
            finish_operation,
        )
    })
}
fn finish_operation<'a>(o: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = o.get(c"host")?;
    let op = a[0];
    let run = o.get(c"run")?;
    o.set(c"operation", op)?;
    let target = op.optional(c"spec")?.optional(c"targetId")?;
    let target = if target.truthy()? {
        target
    } else if run.truthy()? {
        run.get(c"targetId")?
    } else {
        o.get(c"name")?
    };
    let reply = op.optional(c"spec")?.optional(c"replyTo")?;
    let reply = if reply.truthy()? {
        reply
    } else if run.truthy()? {
        run.get(c"replyTo")?
    } else {
        run
    };
    o.set(c"target", target)?;
    o.set(c"reply", reply)?;
    if reply.truthy()? {
        pending(s, reply, o.get(c"id")?, None)?;
    }
    if op.truthy()? && terminal(op.get(c"status")?)? {
        return undef(o);
    }
    let mode = fallback(op.optional(c"spec")?.optional(c"resultMode")?, V::Null)?;
    if mode.is_string("async")? {
        let msg = text(
            o,
            "The worker finished without calling dispatch_slave to submit the async receipt.",
        )?;
        return then(
            call(
                dep(s, c"getOrchestrationRuntime", &[])?,
                c"completeDispatch",
                &[
                    o.get(c"id")?,
                    fields(
                        o,
                        &[
                            ("status", text(o, "failed")?),
                            ("sessionName", o.get(c"name")?),
                            ("text", msg),
                            ("error", msg),
                            ("source", text(o, "missing_dispatch_slave")?),
                        ],
                    )?,
                ],
            )?,
            o,
            |o, _| undef(o),
        );
    }
    then(
        call(
            dep(s, c"getOrchestrationRuntime", &[])?,
            c"completeDispatch",
            &[
                o.get(c"id")?,
                fields(
                    o,
                    &[
                        ("status", text(o, "completed")?),
                        ("sessionName", o.get(c"name")?),
                        ("text", output(o)?),
                        (
                            "source",
                            text(
                                o,
                                if mode.is_string("sync")? {
                                    "sync_final_output"
                                } else {
                                    "turn_final_output"
                                },
                            )?,
                        ),
                    ],
                )?,
            ],
        )?,
        o,
        |o, a| {
            if !a[0].get(c"ok")?.truthy()? && a[0].get(c"code")?.is_string("not_found")? {
                let s = o.get(c"host")?;
                let body = output(o)?;
                let reply = o.get(c"reply")?;
                if reply.truthy()? && registry(s, c"persistedSessions", reply)?.truthy()? {
                    call(
                        dep(s, c"getSessionDelivery", &[])?,
                        c"deliverContinuation",
                        &[
                            reply,
                            concat(
                                o,
                                &[
                                    text(o, "[Reply from ")?,
                                    o.get(c"target")?,
                                    text(o, "]\n")?,
                                    body,
                                ],
                            )?,
                        ],
                    )?;
                } else {
                    push(
                        s,
                        &mut [
                            concat(
                                o,
                                &[
                                    text(o, "[Reply from ")?,
                                    o.get(c"target")?,
                                    text(o, "]\n")?,
                                    body,
                                ],
                            )?,
                            fields(
                                o,
                                &[(
                                    "sessionId",
                                    fallback(
                                        o.get(c"operation")?.optional(c"resultSessionId")?,
                                        V::from(GATEWAY),
                                    )?,
                                )],
                            )?,
                        ],
                    )?;
                }
            }
            undef(o)
        },
    )
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let raw = if a[0].truthy()? {
        a[0]
    } else {
        fields(p, &[])?
    };
    let d = fields(p, &[])?;
    for k in [
        c"persistedSessions",
        c"chatSessions",
        c"directories",
        c"logger",
        c"appendEvent",
        c"getSessionDelivery",
        c"normalizeEffort",
        c"dispatchTargetHintFor",
        c"cwdForSession",
        c"getSetSessionStatus",
        c"isTargetBusy",
        c"getOrchestrationRuntime",
        c"getTaskContextHost",
        c"getCreateSessionRecord",
        c"appendChatMessage",
        c"chatBroadcast",
    ] {
        d.set(k, raw.get(k)?)?;
    }
    for k in [c"persistedSessions", c"chatSessions", c"directories"] {
        let v = d.get(k)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(p.type_error(&format!(
                "[gateway-host] {} map is required",
                k.to_string_lossy()
            )));
        }
    }
    let logger = d.get(c"logger")?;
    if !logger.truthy()? || !callable(logger.get(c"warn")?)? {
        return Err(p.type_error("[gateway-host] logger.warn is required"));
    }
    for k in [
        c"appendEvent",
        c"getSessionDelivery",
        c"normalizeEffort",
        c"dispatchTargetHintFor",
        c"cwdForSession",
        c"getSetSessionStatus",
        c"isTargetBusy",
        c"getOrchestrationRuntime",
        c"getTaskContextHost",
        c"getCreateSessionRecord",
        c"appendChatMessage",
        c"chatBroadcast",
    ] {
        if !callable(d.get(k)?)? {
            return Err(p.type_error(&format!(
                "[gateway-host] {} must be a function",
                k.to_string_lossy()
            )));
        }
    }
    let s = fields(
        p,
        &[
            ("deps", d),
            ("ports", p),
            ("seen", p.global()?.get(c"Set")?.construct(&[])?),
            ("runs", p.global()?.get(c"Map")?.construct(&[])?),
        ],
    )?;
    let api = fields(
        s,
        &[
            ("GATEWAY_ID", text(s, GATEWAY)?),
            ("VOICE_ROUTER_ID", text(s, VOICE)?),
        ],
    )?;
    api.spread_from(defaulted_methods(
        s,
        &[
            ("buildGatewayPrompt", 1, 2, prompt),
            ("pushToGateway", 1, 2, push),
            ("validateDispatchTarget", 1, 3, validate),
            ("handleGatewayTurnComplete", 1, 4, turn_complete),
            ("handleGatewayControl", 0, 0, |s, _| flag(s, false)),
            ("recordRouterAdmission", 0, 1, record),
            ("dispatchToSession", 2, 3, dispatch),
            ("cancelDispatchRun", 1, 1, cancel),
            ("finalizeDispatch", 3, 3, finalize),
        ],
    )?)?;
    let bus = p.get(c"bus")?;
    call(
        bus,
        c"on",
        &[
            text(s, "chat:gateway-turn-complete")?,
            api.get(c"handleGatewayTurnComplete")?,
        ],
    )?;
    call(
        bus,
        c"on",
        &[
            text(s, "chat:dispatch-complete")?,
            function(s, "dispatchComplete", 3, 3, |s, a| {
                let o = fields(s, &[("id", a[0])])?;
                recover(finalize(s, a)?, o, |o, a| {
                    call(
                        o.global()?.get(c"console")?,
                        c"error",
                        &[concat(
                            o,
                            &[
                                text(o, "[multicc/dispatch] finalize ")?,
                                o.get(c"id")?,
                                text(o, " failed: ")?,
                                a[0].get(c"message")?,
                            ],
                        )?],
                    )?;
                    undef(o)
                })?;
                undef(s)
            })?,
        ],
    )?;
    Ok(api)
}
#[napi]
pub fn gateway_host_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(p, &[("createGatewayHost", 1, create)])?.raw())
}
