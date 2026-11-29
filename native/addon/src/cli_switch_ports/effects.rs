use super::*;
fn reset<'a>(p: L<'a>, chat: L<'a>, session: L<'a>) -> Result<()> {
    if !chat.truthy()? {
        return Ok(());
    }
    let o = opts(p)?;
    let runner = chat.get(c"_activeRunner")?;
    call(o, c"assignKillReason", &[runner, text(p, "cli_switch")?])?;
    let attempt = runner.optional(c"providerAttempt")?;
    if attempt.truthy()? {
        call(
            o,
            c"finishProviderAttempt",
            &[
                attempt,
                fields(
                    p,
                    &[
                        ("outcome", text(p, "failed")?),
                        ("errorCategory", text(p, "cancelled")?),
                        ("reasonCode", text(p, "cli_switch")?),
                    ],
                )?,
            ],
        )?;
    }
    let proc = chat.get(c"claudeProc")?;
    if proc.truthy()? {
        p.catch(|| call(proc, c"kill", &[text(p, "SIGTERM")?]))?;
        chat.assign(c"claudeProc", null(p)?)?
    }
    call(o, c"cancelClassify", &[chat])?;
    let plan = core("resetPlan", facts(session)?)?;
    if plan.get(c"refreshCwd")?.truthy()? && callable(o.get(c"cwdForSession")?)? {
        p.catch(|| {
            let cwd = call(o, c"cwdForSession", &[session])?;
            if cwd.truthy()? {
                chat.assign(c"cwd", cwd)?
            }
            Ok(())
        })?;
    }
    let changes = spread(plan.get(c"fields")?)?;
    changes.delete(c"streamReplay")?;
    call(p.global()?.get(c"Object")?, c"assign", &[chat, changes])?;
    call(o, c"clearReplay", &[session.get(c"id")?])?;
    Ok(())
}
fn publish<'a>(owner: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let p = owner.get(c"state")?;
    let o = opts(p)?;
    let session = owner.get(c"session")?;
    let id = session.get(c"id")?;
    let from = owner.get(c"fromCli")?;
    let cli = owner.get(c"targetCli")?;
    call(call(o, c"getChatStream", &[])?, c"close", &[id])?;
    reset(p, get(o.get(c"chatSessions")?, id)?, session)?;
    let switch = owner.get(c"switch")?;
    let shared = fields(
        p,
        &[
            ("fromCli", from),
            ("targetCli", cli),
            ("handoffId", owner.get(c"handoff")?.get(c"id")?),
            ("reused", owner.get(c"result")?.get(c"reused")?),
            ("fresh", flag(p, switch.get(c"fresh")?.is_true()?)?),
            ("subagentChange", owner.get(c"change")?),
        ],
    )?;
    let notice = core(
        "switchNotice",
        copy(
            shared,
            &[
                ("session", facts(session)?),
                ("forced", flag(p, switch.get(c"forced")?.is_true()?)?),
                ("now", owner.get(c"now")?),
            ],
        )?,
    )?;
    let forced = notice.get(c"forced")?;
    if forced.truthy()? {
        call(o, c"chatBroadcast", &[id, forced])?;
    }
    call(
        root(p)?,
        c"appendNotice",
        &[o, id, notice.get(c"message")?, from, cli],
    )?;
    let dir = session.get(c"dirId")?;
    call(
        o,
        c"appendEvent",
        &[
            dir,
            text(p, "session_cli_changed")?,
            notice.get(c"eventText")?,
            id,
        ],
    )?;
    call(
        o,
        c"chatBroadcast",
        &[
            id,
            core("switchEvent", merged(p, &[view(p, session)?, shared])?)?,
        ],
    )?;
    if dir.truthy()? {
        call(o, c"workspaceBroadcast", &[dir, notice.get(c"workspace")?])?;
    }
    undef(p)
}
pub(super) fn perform<'a>(p: L<'a>, session: L<'a>, cli: L<'a>, switch: L<'a>) -> Result<L<'a>> {
    let o = opts(p)?;
    let cli = call(
        root(p)?.get(c"capability")?,
        c"nameOf",
        &[call(string(coalesce(cli, text(p, "")?)?)?, c"trim", &[])?],
    )?;
    let id = session.get(c"id")?;
    let from = or(session.get(c"cli")?, text(p, "claude")?)?;
    let now = p.get(c"clock")?.call_plain(&[])?;
    let history = call(o, c"getHistory", &[id])?;
    let git = switch.get(c"gitSnapshot")?;
    let git = if git.truthy()? {
        git
    } else {
        fields(
            p,
            &[
                ("branch", or(session.get(c"branch")?, null(p)?)?),
                ("head", null(p)?),
                ("changes", array(p)?),
            ],
        )?
    };
    let checkpoint = call(
        o,
        c"buildHandoffCheckpoint",
        &[fields(
            p,
            &[
                ("session", session),
                ("fromCli", from),
                ("toCli", cli),
                ("history", history),
                ("git", git),
                ("now", now),
            ],
        )?],
    )?;
    let before = subagent::snapshot(session.get(c"subagent")?)?;
    let result = call(
        o,
        c"activateCliState",
        &[
            session,
            cli,
            fields(
                p,
                &[
                    ("fresh", flag(p, switch.get(c"fresh")?.is_true()?)?),
                    ("defaults", defaults(p, cli)?),
                    (
                        "nativeSessionExists",
                        function(switch, "nativeSessionExists", 0, 0, |s, _| {
                            s.get(c"prepared")?.get(c"nativeSessionExists")
                        })?,
                    ),
                    ("now", now),
                ],
            )?,
        ],
    )?;
    let change = subagent::follow(p, session, before)?;
    let stale = result.get(c"staleNativeSessionId")?;
    if stale.truthy()? {
        call(p.global()?.get(c"console")?,c"warn",&[text(p,&format!("[multicc/cli-switch] [{}] {} native session {} no longer exists; switching without reuse",s(id)?,s(cli)?,s(stale)?))?])?;
    }
    let factory = or(o.get(c"handoffIdFactory")?, root(p)?.get(c"handoffId")?)?;
    let handoff = core(
        "handoff",
        fields(
            p,
            &[
                ("id", factory.call_plain(&[])?),
                ("fromCli", from),
                ("targetCli", cli),
                ("checkpoint", checkpoint),
                ("reused", result.get(c"reused")?),
            ],
        )?,
    )?;
    session.assign(c"pendingCliHandoff", handoff)?;
    call(o, c"rememberActiveCliState", &[session, now])?;
    let owner = fields(
        p,
        &[
            ("state", p),
            ("switch", switch),
            ("session", session),
            ("fromCli", from),
            ("targetCli", cli),
            ("handoff", handoff),
            ("result", result),
            ("change", change),
            ("now", now),
        ],
    )?;
    let send = function(owner, "publish", 0, 0, publish)?;
    if !switch.get(c"deferEffects")?.truthy()? {
        send.call_plain(&[])?;
    }
    fields(
        p,
        &[("result", result), ("handoff", handoff), ("publish", send)],
    )
}
