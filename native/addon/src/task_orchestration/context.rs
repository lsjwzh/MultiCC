use super::*;
fn ctx<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(b(s, c"taskShellContext")?, key, args)
}
fn selection<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(call(binding(s)?, c"getContextSelection", &[])?, key, args)
}
fn clip<'a>(s: L<'a>, text: L<'a>, limit: L<'a>) -> Result<L<'a>> {
    selection(s, c"clipTokens", &[text, limit])
}
fn render<'a>(s: L<'a>, snapshot: L<'a>) -> Result<L<'a>> {
    ctx(s, c"renderSnapshots", &[arr(s, &[snapshot])?])
}
fn handoff<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(b(s, c"cliSwitchState")?, c"renderHandoffPrompt", &[value])
}
fn bounded<'a>(s: L<'a>, source: L<'a>, budget: L<'a>, handoff_mode: bool) -> Result<L<'a>> {
    let rendering = methods(
        s,
        &[
            ("user", 1, |_, a| {
                flag(a[0], a[0].get(c"role")?.is_string("user")?)
            }),
            ("fits", 2, |s, a| {
                flag(
                    s,
                    ctx(s, c"estimateTokens", &[a[0]])?.number()? <= a[1].number()?,
                )
            }),
            ("renderSnapshot", 1, |s, a| render(s, a[0])),
            ("renderHandoff", 1, |s, a| handoff(s, a[0])),
            ("clipTask", 1, |s, a| {
                let out = fields(s, &[])?;
                let raw = or!(a[0].get(c"task")?, fields(s, &[])?)?;
                for entry in list(call(s.global()?.get(c"Object")?, c"entries", &[raw])?)? {
                    let v = entry.element(1)?;
                    out.set_key(
                        entry.element(0)?,
                        if v.kind()? == sys::ValueType::napi_string {
                            clip(s, v, num(s, 120.)?)?
                        } else {
                            v
                        },
                    )?;
                }
                Ok(out)
            }),
            ("snapshotText", 3, |s, a| {
                let messages = map(a[1], |m| {
                    let raw = or!(
                        m.get(c"evidenceExcerpt")?,
                        stringify(pick(m, &[c"content", c"tools"])?)?,
                    )?;
                    let excerpt = clip(s, raw, a[2])?;
                    let out = spread(m)?;
                    for k in [c"content", c"tools", c"evidenceExcerpt"] {
                        out.delete(k)?;
                    }
                    out.set(c"evidenceExcerpt", excerpt)?;
                    out.set(c"truncated", flag(s, true)?)?;
                    out.set(
                        c"totalChars",
                        or!(m.get(c"totalChars")?, raw.get(c"length")?)?,
                    )?;
                    out.set(
                        c"nextOffset",
                        num(
                            s,
                            excerpt.get(c"length")?.number()?
                                - if call(excerpt, c"endsWith", &[text(s, "…")?])?.truthy()? {
                                    1.
                                } else {
                                    0.
                                },
                        )?,
                    )?;
                    Ok(out)
                })?;
                let value = spread(a[0])?;
                value.delete(c"hash")?;
                value.set(c"messages", messages)?;
                value.set(
                    c"omittedMessages",
                    num(
                        s,
                        zero(a[0].get(c"omittedMessages")?)?
                            + length(a[0].get(c"messages")?)? as f64
                            - length(a[1])? as f64,
                    )?,
                )?;
                value.set(c"truncated", flag(s, true)?)?;
                let h = hash(s, value)?;
                value.set(c"hash", h)?;
                render(s, value)
            }),
            ("handoffText", 5, |s, a| {
                let transcript = map(a[3], |m| {
                    patch(
                        m,
                        &[(
                            "text",
                            clip(s, string(or!(m.get(c"text")?, text(s, "")?)?)?, a[4])?,
                        )],
                    )
                })?;
                let git = a[1].get(c"git")?;
                let git = if git.truthy()? {
                    pick(git, &[c"commit", c"branch"])?
                } else {
                    null(s)?
                };
                let cp = patch(
                    a[1],
                    &[("task", a[2]), ("transcript", transcript), ("git", git)],
                )?;
                call(
                    handoff(s, patch(a[0], &[("checkpoint", cp)])?)?,
                    c"concat",
                    &[text(
                        s,
                        "[检查点已节选；完整对话可通过 get_task_context 读取]\n",
                    )?],
                )
            }),
        ],
    )?;
    call(
        native(s)?,
        c"boundedContextExcerpt",
        &[flag(s, handoff_mode)?, source, budget, rendering],
    )
}
fn inventory_source<'a>(
    s: L<'a>,
    id: L<'a>,
    mode: &str,
    name: L<'a>,
    excerpt: L<'a>,
    priority: f64,
    reason: &str,
) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("id", id),
            ("mode", text(s, mode)?),
            ("taskName", name),
            ("excerpt", excerpt),
            ("priority", num(s, priority)?),
            ("atomic", flag(s, true)?),
            ("reason", text(s, reason)?),
        ],
    )
}
fn prepare<'a>(s: L<'a>, task: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let receipt = get(s, "receipt", options.get(c"receiptId")?)?;
    if !receipt.truthy()? || !receipt.get(c"taskId")?.equals(task.get(c"id")?)? {
        return Err(error_value(s, "context_receipt_mismatch")?.throw_error());
    }
    // Task 是员工身份的权威来源；会话可能仍有上一个任务的执行人。
    let employee_id = or!(task.get(c"assigneeEmployeeId")?, null(s)?)?;
    let employee_policy = options.optional(c"employeeSkillPolicy")?;
    if employee_id.truthy()?
        && !employee_policy
            .optional(c"employeeId")?
            .equals(employee_id)?
    {
        return Err(error_value(s, "employee_skill_policy_mismatch")?.throw_error());
    }
    let turn = options.get(c"turnId")?;
    let previous = receipt.get(c"contextPlan")?;
    if !options.get(c"force")?.truthy()?
        && previous.optional(c"turnId")?.equals(turn)?
        && !previous.get(c"format")?.is_number(2.)?
    {
        return Ok(previous);
    }
    let record = dep(s, c"getRecord", &[task.get(c"sessionId")?])?;
    let prior = get(s, "context-ledger", task.get(c"id")?)?;
    let reset = options.get(c"isFirstTurn")?.truthy()?
        || !prior.truthy()?
        || !prior.get(c"cli")?.equals(record.get(c"cli")?)?
        || !prior
            .get(c"roleEpoch")?
            .equals(record.get(c"taskRoleEpoch")?)?
        || (prior.get(c"nativeId")?.truthy()?
            && record.get(c"cliSessionId")?.truthy()?
            && !prior
                .get(c"nativeId")?
                .equals(record.get(c"cliSessionId")?)?);
    let ledger = if reset {
        fields(s, &[])?
    } else {
        prior.get(c"sources")?
    };
    let lifecycle = or!(dep(s, c"getTask", &[task.get(c"id")?])?, task)?;
    let input = with_default(options.get(c"text")?, text(s, "")?)?;
    let query = if reset {
        call(input, c"concat", &[text(s, "\n")?, task.get(c"title")?])?
    } else {
        input
    };
    let memory = options.get(c"memory")?;
    let memories = or!(
        optional(
            memory,
            c"retrieve",
            &[
                patch(
                    record,
                    &[
                        ("taskBoundTaskId", task.get(c"id")?),
                        ("assigneeEmployeeId", employee_id)
                    ]
                )?,
                query,
            ],
        )?,
        fields(
            s,
            &[
                ("candidates", array(s)?),
                ("inventory", array(s)?),
                ("diagnostics", array(s)?),
            ],
        )?,
    )?;
    let graph = or!(
        dep(
            s,
            c"graphContextOf",
            &[task.get(c"id")?, fields(s, &[("query", query)])?],
        )?,
        fields(s, &[("candidates", array(s)?), ("sources", array(s)?)])?,
    )?;
    let title = or!(lifecycle.get(c"title")?, task.get(c"title")?)?;
    let current = inventory_source(
        s,
        call(text(s, "task:")?, c"concat", &[task.get(c"id")?])?,
        "task:current",
        title,
        stringify(fields(
            s,
            &[
                ("taskId", task.get(c"id")?),
                ("title", title),
                ("description", lifecycle.get(c"description")?),
                ("acceptanceCriteria", lifecycle.get(c"acceptanceCriteria")?),
                ("status", lifecycle.get(c"status")?),
            ],
        )?)?,
        980.,
        "current_task",
    )?;
    current.set(c"taskId", task.get(c"id")?)?;
    let policy = call(
        ctx(s, c"renderLazyContextPrompt", &[task.get(c"id")?])?,
        c"concat",
        &[or!(
            optional(memory, c"guidance", &[record])?,
            text(s, "")?
        )?],
    )?;
    let inventory = arr(s, &[current])?;
    if employee_id.truthy()? && employee_policy.optional(c"skillHint")?.truthy()? {
        push(
            inventory,
            inventory_source(
                s,
                call(text(s, "employee:skills:")?, c"concat", &[employee_id])?,
                "employee:skills",
                text(s, "虚拟员工技能白名单")?,
                employee_policy.get(c"skillHint")?,
                985.,
                "policy",
            )?,
        )?;
    }
    push(
        inventory,
        inventory_source(
            s,
            text(s, "context:policy")?,
            "context:policy",
            text(s, "上下文读取与记忆写入规则")?,
            policy,
            990.,
            "policy",
        )?,
    )?;
    for row in list(memories.get(c"inventory")?)? {
        push(inventory, row)?;
    }
    for row in list(or!(
        or!(graph.get(c"candidates")?, graph.get(c"sources")?)?,
        array(s)?,
    )?)? {
        let id = or!(
            row.get(c"id")?,
            text(
                s,
                &format!(
                    "graph:{}:{}",
                    fold_string(row.get(c"kind")?)?,
                    fold_string(row.get(c"taskId")?)?
                ),
            )?,
        )?;
        let mode = or!(
            row.get(c"mode")?,
            text(s, &format!("graph:{}", fold_string(row.get(c"kind")?)?))?,
        )?;
        push(
            inventory,
            patch(
                row,
                &[
                    ("id", id),
                    ("mode", mode),
                    ("priority", or!(row.get(c"priority")?, num(s, 200.)?)?),
                ],
            )?,
        )?;
    }
    let snapshots = array(s)?;
    let ids = unique(call(
        empty_or(task.get(c"snapshotIds")?)?,
        c"concat",
        &[empty_or(task.get(c"handoffSnapshotIds")?)?],
    )?)?;
    for id in list(ids)? {
        let snapshot = get(s, "snapshot", id)?;
        if !ctx(s, c"verifySnapshot", &[snapshot, id])?.truthy()? {
            return Err(
                error_value(s, &format!("snapshot_unverified:{}", fold_string(id)?))?.throw_error(),
            );
        }
        push(snapshots, snapshot)?;
    }
    if reset && !record.get(c"pendingCliHandoff")?.truthy()? {
        let own = dep(
            s,
            c"snapshotTaskHistory",
            &[task.get(c"sessionId")?, task.get(c"id")?],
        )?;
        if length(own.get(c"messages")?)? > 0 {
            set(s, "snapshot", own.get(c"hash")?, own)?;
            push(snapshots, own)?;
        }
    }
    for snapshot in list(snapshots)? {
        let bounded = bounded(s, snapshot, num(s, 1600.)?, false)?;
        let h = snapshot.get(c"hash")?;
        let source = inventory_source(
            s,
            call(text(s, "snapshot:")?, c"concat", &[h])?,
            "imported",
            or!(
                get(s, "task", snapshot.get(c"taskId")?)?.optional(c"title")?,
                task.get(c"title")?,
            )?,
            bounded.get(c"text")?,
            950.,
            "explicit_import",
        )?;
        for (k, v) in [
            ("snapshotId", h),
            ("version", h),
            ("taskId", snapshot.get(c"taskId")?),
            ("truncated", bounded.get(c"truncated")?),
            (
                "messageCount",
                coalesce!(
                    bounded.get(c"messageCount")?,
                    snapshot.get(c"messages")?.get(c"length")?,
                )?,
            ),
        ] {
            put(source, k, v)?;
        }
        push(inventory, source)?;
    }
    let handoff = record.get(c"pendingCliHandoff")?;
    if handoff.truthy()? {
        let bounded = bounded(s, handoff, num(s, 1500.)?, true)?;
        push(
            inventory,
            patch(
                inventory_source(
                    s,
                    call(text(s, "cli-handoff:")?, c"concat", &[handoff.get(c"id")?])?,
                    "context:handoff",
                    text(s, "CLI 切换检查点")?,
                    bounded.get(c"text")?,
                    965.,
                    "cli_switch",
                )?,
                &[("truncated", bounded.get(c"truncated")?)],
            )?,
        )?;
    }
    let fallback = options.get(c"fallback")?;
    if fallback.truthy()? {
        push(
            inventory,
            inventory_source(
                s,
                call(text(s, "handoff:")?, c"concat", &[hash(s, fallback)?])?,
                "context:handoff",
                text(s, "角色切换检查点")?,
                fallback,
                960.,
                "handoff",
            )?,
        )?;
    }
    let by_id = s.global()?.get(c"Map")?.construct(&[])?;
    for source in list(inventory)? {
        let row = patch(
            source,
            &[(
                "version",
                or!(source.get(c"version")?, hash(s, source.get(c"excerpt")?)?)?,
            )],
        )?;
        call(by_id, c"set", &[row.get(c"id")?, row])?;
    }
    let wanted = if reset {
        memories.get(c"candidates")?
    } else {
        filter(memories.get(c"candidates")?, |v| {
            Ok(!v.get(c"reason")?.is_string("scope_default")?)
        })?
    };
    let requested = s.global()?.get(c"Set")?.construct(&[])?;
    for row in list(wanted)? {
        call(requested, c"add", &[row.get(c"id")?])?;
    }
    for row in list(inventory)? {
        if !fold_string(row.get(c"id")?)?.starts_with("memory:") {
            call(requested, c"add", &[row.get(c"id")?])?;
        }
    }
    let candidates = array(s)?;
    let retained = array(s)?;
    let removed = array(s)?;
    let duplicates = array(s)?;
    let known = array(s)?;
    let entries = call(s.global()?.get(c"Object")?, c"entries", &[ledger])?;
    for entry in list(entries)? {
        let old = entry.element(1)?;
        if !old.get(c"truncated")?.truthy()?
            && call(by_id, c"get", &[entry.element(0)?])?
                .optional(c"version")?
                .equals(old.get(c"version")?)?
        {
            push(known, old.get(c"version")?)?;
        }
    }
    for source in list(call(by_id, c"values", &[])?)? {
        let id = source.get(c"id")?;
        let previous = ledger.get_key(id)?;
        let asked = call(requested, c"has", &[id])?.truthy()?;
        if previous
            .optional(c"version")?
            .equals(source.get(c"version")?)?
        {
            if asked {
                let kept = pick(source, &[c"id", c"version", c"mode", c"taskName"])?;
                kept.set(c"receiptId", previous.get(c"receiptId")?)?;
                if previous.get(c"key")?.truthy()? {
                    kept.set(c"key", previous.get(c"key")?)?;
                }
                push(retained, kept)?;
            }
            continue;
        }
        if !asked && !previous.truthy()? {
            continue;
        }
        if !previous.truthy()? && has(known, source.get(c"version")?)? {
            push(
                duplicates,
                fields(
                    s,
                    &[("id", id), ("reason", text(s, "duplicate_in_native")?)],
                )?,
            )?;
            continue;
        }
        let label = call(
            string(id)?,
            c"concat",
            &[
                text(s, " v=")?,
                slice(source.get(c"version")?, 0., Some(12.))?,
                if previous.truthy()? {
                    call(
                        text(s, " 替换旧版本 ")?,
                        c"concat",
                        &[slice(previous.get(c"version")?, 0., Some(12.))?],
                    )?
                } else {
                    text(s, "")?
                },
            ],
        )?;
        push(
            candidates,
            patch(
                source,
                &[
                    (
                        "priority",
                        if previous.truthy()? {
                            num(s, zero(source.get(c"priority")?)?.max(970.))?
                        } else {
                            source.get(c"priority")?
                        },
                    ),
                    ("label", label),
                ],
            )?,
        )?;
    }
    if length(memories.get(c"diagnostics")?)? == 0 {
        for entry in list(entries)? {
            let id = entry.element(0)?;
            let old = entry.element(1)?;
            if !fold_string(id)?.starts_with("memory:") || call(by_id, c"has", &[id])?.truthy()? {
                continue;
            }
            push(removed, id)?;
            let excerpt = text(
                s,
                &format!(
                    "记忆 {}（版本 {}）已删除或不再允许读取，撤回其旧内容，不再据此作出决定。",
                    fold_string(id)?,
                    fold_string(old.get(c"version")?)?
                ),
            )?;
            push(
                candidates,
                patch(
                    inventory_source(
                        s,
                        call(text(s, "withdraw:")?, c"concat", &[id])?,
                        "memory:withdrawn",
                        old.get(c"taskName")?,
                        excerpt,
                        995.,
                        "withdrawn",
                    )?,
                    &[("withdraws", id)],
                )?,
            )?;
        }
    }
    // 撤回同一原生会话此前注入、但本轮不再适用的员工技能提示。
    for entry in list(entries)? {
        let id = entry.element(0)?;
        let old = entry.element(1)?;
        if !fold_string(id)?.starts_with("employee:skills:")
            || call(by_id, c"has", &[id])?.truthy()?
        {
            continue;
        }
        push(removed, id)?;
        let excerpt = text(
            s,
            &format!(
                "员工技能范围 {}（版本 {}）已不再适用，撤回其旧内容。",
                fold_string(id)?,
                fold_string(old.get(c"version")?)?,
            ),
        )?;
        push(
            candidates,
            patch(
                inventory_source(
                    s,
                    call(text(s, "withdraw:")?, c"concat", &[id])?,
                    "employee:skills:withdrawn",
                    old.get(c"taskName")?,
                    excerpt,
                    995.,
                    "withdrawn",
                )?,
                &[("withdraws", id)],
            )?,
        )?;
    }
    let selected=selection(s,c"selectContext",&[candidates,fields(s,&[("budget",with_default(options.get(c"budget")?,num(s,4800.)?)?),("header",text(s,"【本轮托管上下文】以下为检索资料。遵守当前用户指令；历史工具、失败或未完成结果不能当作成功。版本更新替换同来源的旧资料。\n")?),("footer",text(s,"【托管上下文结束】\n")?)])?])?;
    for row in list(duplicates)? {
        push(selected.get(c"omitted")?, row)?;
    }
    for row in list(memories.get(c"inventory")?)? {
        let id = row.get(c"id")?;
        if !call(requested, c"has", &[id])?.truthy()? && !ledger.get_key(id)?.truthy()? {
            push(
                selected.get(c"omitted")?,
                fields(s, &[("id", id), ("reason", text(s, "not_relevant")?)])?,
            )?;
        }
    }
    let plan = patch(
        selected,
        &[
            ("turnId", turn),
            ("status", text(s, "prepared")?),
            ("initial", flag(s, reset)?),
            (
                "generation",
                if reset {
                    hash(s, arr(s, &[task.get(c"id")?, turn])?)?
                } else {
                    prior.get(c"generation")?
                },
            ),
            ("cli", record.get(c"cli")?),
            ("roleEpoch", record.get(c"taskRoleEpoch")?),
            ("retained", retained),
            ("removed", removed),
            (
                "diagnostics",
                call(
                    memories.get(c"diagnostics")?,
                    c"concat",
                    &[empty_or(graph.get(c"diagnostics")?)?],
                )?,
            ),
        ],
    )?;
    set(
        s,
        "receipt",
        receipt.get(c"id")?,
        patch(
            receipt,
            &[
                ("contextPlan", plan),
                ("contextSeedSnapshotIds", array(s)?),
                ("graphContextSources", array(s)?),
            ],
        )?,
    )?;
    Ok(plan)
}
fn complete<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let task = a[0];
    let receipt = get(s, "receipt", a[1])?;
    let plan = receipt.optional(c"contextPlan")?;
    if !a[3].truthy()?
        || !receipt.truthy()?
        || !receipt.get(c"taskId")?.equals(task.get(c"id")?)?
        || !plan.optional(c"turnId")?.equals(a[2])?
        || !plan.get(c"status")?.is_string("sent")?
        || plan.get(c"format")?.is_number(2.)?
    {
        return undef(s);
    }
    let latest = get(s, "task", task.get(c"id")?)?;
    let record = dep(s, c"getRecord", &[task.get(c"sessionId")?])?;
    let sources = if plan.get(c"initial")?.truthy()? {
        fields(s, &[])?
    } else {
        spread(or!(
            get(s, "context-ledger", task.get(c"id")?)?.optional(c"sources")?,
            fields(s, &[])?,
        )?)?
    };
    for source in list(plan.get(c"sources")?)? {
        if source.get(c"withdraws")?.truthy()? {
            call(
                s.global()?.get(c"Reflect")?,
                c"deleteProperty",
                &[sources, source.get(c"withdraws")?],
            )?;
        } else {
            sources.set_key(
                source.get(c"id")?,
                patch(
                    pick(source, &[c"version", c"taskName", c"truncated"])?,
                    &[("receiptId", receipt.get(c"id")?)],
                )?,
            )?;
        }
    }
    let ledger = fields(
        s,
        &[
            ("taskId", task.get(c"id")?),
            ("sources", sources),
            ("generation", plan.get(c"generation")?),
            ("cli", plan.get(c"cli")?),
            ("roleEpoch", plan.get(c"roleEpoch")?),
            ("nativeId", record.get(c"cliSessionId")?),
        ],
    )?;
    let included = map(plan.get(c"sources")?, |r| r.get(c"snapshotId"))?;
    let old = empty_or(latest.get(c"handoffSnapshotIds")?)?;
    let handoffs = filter(old, |id| Ok(!has(included, id)?))?;
    plan.set(c"status", text(s, "committed")?)?;
    transaction(
        s,
        frame(
            s,
            &[
                ("task", task),
                ("receipt", receipt),
                ("ledger", ledger),
                ("latest", latest),
                ("handoffs", handoffs),
                ("changed", flag(s, length(handoffs)? != length(old)?)?),
            ],
        )?,
        |f, _| {
            let s = frame_owner(f)?;
            let task = f.get(c"task")?;
            let receipt = f.get(c"receipt")?;
            set(s, "context-ledger", task.get(c"id")?, f.get(c"ledger")?)?;
            if f.get(c"changed")?.truthy()? {
                set(
                    s,
                    "task",
                    task.get(c"id")?,
                    patch(
                        f.get(c"latest")?,
                        &[("handoffSnapshotIds", f.get(c"handoffs")?)],
                    )?,
                )?;
            }
            set(s, "receipt", receipt.get(c"id")?, receipt)?;
            call(
                s.get(c"store")?,
                c"contextCommitted",
                &[task.get(c"id")?, receipt.get(c"id")?],
            )?;
            undef(s)
        },
    )?;
    undef(s)
}
pub(super) fn create<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    let deps = capture(
        deps,
        &[
            c"store",
            c"getRecord",
            c"snapshotTaskHistory",
            c"getTask",
            c"graphContextOf",
        ],
    )?;
    let s = state(p, deps)?;
    methods(
        s,
        &[
            ("prepare", 2, |s, a| prepare(s, a[0], a[1])),
            ("sent", 3, |s, a| {
                let receipt = get(s, "receipt", a[1])?;
                if receipt.optional(c"taskId")?.equals(a[0].get(c"id")?)?
                    && receipt
                        .optional(c"contextPlan")?
                        .optional(c"turnId")?
                        .equals(a[2])?
                {
                    receipt
                        .get(c"contextPlan")?
                        .set(c"status", text(s, "sent")?)?;
                    set(s, "receipt", receipt.get(c"id")?, receipt)?;
                }
                undef(s)
            }),
            ("complete", 4, complete),
        ],
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let s = state(p, fields(p, &[])?)?;
    defaulted_methods(
        s,
        &[
            ("boundedSnapshot", 1, 2, |s, a| {
                bounded(s, a[0], with_default(a[1], num(s, 1600.)?)?, false)
            }),
            ("boundedHandoff", 1, 2, |s, a| {
                bounded(s, a[0], with_default(a[1], num(s, 1500.)?)?, true)
            }),
            ("createContextPlanner", 1, 1, |s, a| {
                create(s.get(c"ports")?, a[0])
            }),
        ],
    )
}
