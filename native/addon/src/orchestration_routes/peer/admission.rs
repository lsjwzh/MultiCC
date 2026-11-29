use super::*;
pub(super) fn admit(p: L<'_>) -> Result<L<'_>> {
    let d = deps(p)?;
    let b = body(p)?;
    if !callable(d.get(c"dispatchToSession")?)? {
        return coded(
            p,
            503,
            "dispatch_unavailable",
            "remote dispatch is not configured on this host",
        );
    }
    let id = trim(b.get(c"operationId")?)?;
    let key = trim(b.get(c"idempotencyKey")?)?;
    let mode = string(or(b.get(c"mode")?, text(p, "")?)?)?;
    if !id.truthy()? || !key.truthy()? || !matches!(s(mode)?.as_str(), "none" | "sync" | "async") {
        return coded(
            p,
            400,
            "invalid_payload",
            "operationId, idempotencyKey and mode are required",
        );
    }
    p.set(c"opId", id)?;
    p.set(c"key", key)?;
    p.set(c"mode", mode)?;
    let target = b.get(c"targetSessionId")?;
    let target = if target.kind()? == sys::ValueType::napi_string {
        trim(target)?
    } else {
        text(p, "")?
    };
    let task = b.get(c"newTask")?;
    if target.truthy()? || !task.truthy()? || !object(task)? {
        return deliver(p, target);
    }
    if !callable(d.get(c"createTask")?)? {
        return coded(
            p,
            503,
            "task_create_unavailable",
            "new_task is not supported on this host",
        );
    }
    let dirs = directory_list(d)?;
    let dir = trim(or(
        task.get(c"dirId")?,
        or(task.get(c"dir_id")?, dirs.element(0)?.optional(c"id")?)?,
    )?)?;
    if !dir.truthy()? {
        return coded(
            p,
            400,
            "dir_id_required",
            "目标电脑上没有可用工作目录，请在 new_task.dir_id 指定目录",
        );
    }
    let input = fields(p, &[("dirId", dir), ("title", trim(task.get(c"title")?)?)])?;
    for k in [c"cli", c"model", c"provider", c"effort"] {
        input.set(k, or(task.get(k)?, undef(p)?)?)?;
    }
    input.set(
        c"clientMsgId",
        cat(
            p,
            &[
                text(p, "cm_")?,
                slice(owner(p)?, 0., Some(12.))?,
                text(p, "_")?,
                id,
            ],
        )?,
    )?;
    then(call(d, c"createTask", &[input])?, p, |p, a| {
        let target = a[0].optional(c"sessionId")?;
        if !target.truthy()? {
            return coded(
                p,
                500,
                "task_create_failed",
                "failed to create remote task session",
            );
        }
        p.set(c"createdTask", a[0].get(c"taskId")?)?;
        deliver(p, target)
    })
}
fn message(p: L<'_>) -> Result<L<'_>> {
    let b = body(p)?;
    let grant = p.get(c"grant")?;
    let mode = s(p.get(c"mode")?)?;
    let machine = or(grant.get(c"name")?, or(owner(p)?, text(p, "remote")?)?)?;
    let master = b.get(c"masterSessionId")?;
    let label = or(
        b.get(c"masterLabel")?,
        or(master, text(p, "remote-session")?)?,
    )?;
    let verb = if mode == "none" {
        "Dispatched from machine"
    } else {
        "Dispatched (two-way) from machine"
    };
    let suffix = if master.truthy()? {
        format!(" · {}", s(master)?)
    } else {
        String::new()
    };
    let mut message = format!(
        "[{verb} \"{}\" by: {}{suffix}]\n\n{}",
        s(machine)?,
        s(label)?,
        s(or(b.get(c"message")?, text(p, "")?)?)?
    );
    if mode == "async" {
        message.push_str(
            &include_str!("../../router_tool_runtime/receipt.txt")
                .trim_end_matches('\n')
                .replace("{operationId}", &s(b.get(c"operationId")?)?),
        );
    }
    if mode == "sync" {
        message.push_str(crate::router_tool_runtime::SYNC_RELAY);
    }
    text(p, &message)
}
fn deliver<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let d = deps(p)?;
    let b = body(p)?;
    let target = if id.truthy()? {
        get(d.get(c"records")?, id)?
    } else {
        null(p)?
    };
    let name = s(id)?;
    if !target.truthy()? {
        return coded(
            p,
            404,
            "target_not_found",
            &format!("target session \"{name}\" was not found"),
        );
    }
    if hidden(target)? {
        return coded(
            p,
            403,
            "target_forbidden",
            &format!(
                "cannot dispatch to {} session \"{name}\"",
                s(target.get(c"type")?)?
            ),
        );
    }
    if target.get(c"kind")?.is_string("terminal")? && !b.get(c"allowTerminal")?.is_true()? {
        return coded(
            p,
            403,
            "terminal_requires_opt_in",
            &format!("target \"{name}\" is a terminal session; pass allow_terminal=true"),
        );
    }
    let grant = p.get(c"grant")?;
    let mode = p.get(c"mode")?;
    let master = fields(
        p,
        &[
            ("machineId", owner(p)?),
            ("grantId", grant.get(c"id")?),
            ("name", or(grant.get(c"name")?, owner(p)?)?),
            (
                "ownerSessionId",
                string(or(b.get(c"masterSessionId")?, text(p, "")?)?)?,
            ),
        ],
    )?;
    let input = fields(
        p,
        &[
            ("ownerSessionId", machine_session(p)?),
            ("replyTo", null(p)?),
            ("oneWay", flag(p, mode.is_string("none")?)?),
            ("resultMode", mode),
            ("requireIdle", flag(p, false)?),
            (
                "idempotencyKey",
                cat(
                    p,
                    &[text(p, "cm:")?, owner(p)?, text(p, ":")?, p.get(c"key")?],
                )?,
            ),
            ("operationId", p.get(c"opId")?),
            ("remoteMaster", master),
        ],
    )?;
    p.set(c"target", target)?;
    p.set(c"targetId", id)?;
    then(
        call(d, c"dispatchToSession", &[id, message(p)?, input])?,
        p,
        admitted,
    )
}
fn admitted<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    if !r.optional(c"ok")?.is_true()? {
        return respond(
            p,
            409,
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    (
                        "code",
                        or(r.optional(c"code")?, text(p, "dispatch_rejected")?)?,
                    ),
                    (
                        "error",
                        or(
                            r.optional(c"error")?,
                            text(p, "dispatch rejected on remote machine")?,
                        )?,
                    ),
                ],
            )?,
        );
    }
    let d = deps(p)?;
    let id = r.get(c"operationId")?;
    let target = p.get(c"target")?;
    let target_id = p.get(c"targetId")?;
    if p.get(c"mode")?.is_string("sync")?
        && callable(d.get(c"subscribeDispatchProgress")?)?
        && callable(d.get(c"notifyRemoteEvent")?)?
    {
        unsub(p, id, false)?;
        // A subscription lives beyond the HTTP response. Retain only its destination and effect.
        let scope = fields(p, &[("deps", d), ("owner", owner(p)?), ("id", id)])?;
        let progress = function(scope, "onProgress", 1, 1, |s, a| {
            notify(
                s,
                "progress",
                fields(s, &[("operationId", s.get(c"id")?), ("progress", a[0])])?,
            )?;
            undef(s)
        })?;
        let sub = call(
            d,
            c"subscribeDispatchProgress",
            &[fields(
                p,
                &[
                    ("operationId", id),
                    ("targetSessionId", target_id),
                    ("onProgress", progress),
                ],
            )?],
        )?;
        if callable(sub)? {
            put(p.get(c"subscriptions")?, id, sub)?;
        }
    }
    respond(
        p,
        200,
        fields(
            p,
            &[
                ("ok", flag(p, true)?),
                ("operationId", id),
                ("status", or(r.get(c"status")?, text(p, "admitted")?)?),
                ("targetSessionId", target_id),
                (
                    "targetLabel",
                    or(
                        target.get(c"label")?,
                        or(target.get(c"name")?, text(p, "")?)?,
                    )?,
                ),
                ("executionSessionId", or(r.get(c"chatId")?, target_id)?),
                (
                    "taskId",
                    or(
                        r.get(c"taskId")?,
                        or(
                            p.get(c"createdTask")?,
                            or(target.get(c"taskBoundTaskId")?, null(p)?)?,
                        )?,
                    )?,
                ),
                ("duplicate", flag(p, r.get(c"duplicate")?.is_true()?)?),
                ("queue", or(r.get(c"queue")?, null(p)?)?),
            ],
        )?,
    )
}
