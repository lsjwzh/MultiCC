//! CLI switch state and host effects over the existing Rust plan.
mod effects;
mod subagent;
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn opts(p: L<'_>) -> Result<L<'_>> {
    p.get(c"options")
}
fn core<'a>(op: &str, input: L<'a>) -> Result<L<'a>> {
    let output = multicc_core::cli_switch_runtime::request(op, &s(stringify(input)?)?)
        .map_err(napi::Error::from_reason)?;
    parse(text(input, &output)?)
}
fn facts(session: L<'_>) -> Result<L<'_>> {
    if !session.truthy()? {
        return null(session);
    }
    let out = pick(
        session,
        &[
            c"id",
            c"type",
            c"kind",
            c"cli",
            c"label",
            c"branch",
            c"provider",
            c"providerSelection",
            c"model",
            c"effort",
            c"agent",
            c"pendingConfiguration",
            c"cliSessionId",
            c"workspaceState",
            c"worktreePath",
        ],
    )?;
    for key in [c"claudeWorkflow", c"preferSubtasks"] {
        let v = session.get(key)?;
        if !v.undefined()? {
            out.set(key, v)?
        }
    }
    out.set(c"streamSessionId", session.get(c"_streamSessionId")?)?;
    Ok(out)
}
fn view<'a>(p: L<'a>, session: L<'a>) -> Result<L<'a>> {
    let o = opts(p)?;
    let out = fields(p, &[("session", facts(session)?)])?;
    for (field, method) in [
        (c"providerName", c"sessionProviderName"),
        (c"providerBaseUrl", c"sessionProviderBaseUrl"),
        (c"effectiveModel", c"effectiveSessionModel"),
        (c"effectiveEffort", c"effectiveSessionEffort"),
    ] {
        out.set(field, call(o, method, &[session])?)?;
    }
    out.set(
        c"subagent",
        call(o, c"serializeSubagent", &[session.get(c"subagent")?])?,
    )?;
    Ok(out)
}
fn defaults<'a>(p: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    let o = opts(p)?;
    let plan = core(
        "defaults",
        fields(
            p,
            &[
                ("cli", cli),
                (
                    "providerDefaults",
                    or(call(o, c"getProviderDefaults", &[])?, obj(p)?)?,
                ),
            ],
        )?,
    )?;
    let fields = plan.get(c"fields")?;
    if plan.get(c"needsCodexEffort")?.truthy()? {
        fields.set(c"effort", call(o, c"codexDefaultReasoningLevel", &[cli])?)?
    }
    Ok(fields)
}
fn busy<'a>(p: L<'a>, id: L<'a>, full: bool) -> Result<L<'a>> {
    let o = opts(p)?;
    let cs = get(o.get(c"chatSessions")?, id)?;
    let stream = call(o, c"getChatStream", &[])?;
    let status = stream.optional(c"status")?;
    let live = if full && status.nullish()? {
        undef(p)?
    } else {
        status.call(stream, &[id])?
    };
    let b = fields(
        p,
        &[
            (
                "chatBusy",
                call(
                    root(p)?.get(c"native")?,
                    c"sessionRuntimeIsChatStateBusy",
                    &[cs],
                )?,
            ),
            ("streamBusy", live.optional(c"busy")?),
            ("streamQueued", live.optional(c"queued")?),
        ],
    )?;
    if full {
        let prep = o.get(c"getPreparation")?;
        if !prep.nullish()? {
            b.set(c"phase", prep.call(o, &[id])?.optional(c"phase")?)?
        }
        b.set(
            c"background",
            flag(p, call(o, c"hasLiveBackgroundTasks", &[id])?.truthy()?)?,
        )?;
        core("busy", b)
    } else {
        fields(
            p,
            &[("busy", core("busy", b)?), ("cs", cs), ("stream", live)],
        )
    }
}
fn config_busy<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if let Some(v) = p.catch(|| busy(p, id, true))? {
        Ok(v)
    } else {
        core("busy", fields(p, &[("observationFailed", flag(p, true)?)])?)
    }
}
fn consume<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let o = opts(p)?;
    let session = get(o.get(c"records")?, id)?;
    let plan = core(
        "consume",
        fields(p, &[("handoff", session.optional(c"pendingCliHandoff")?)])?,
    )?;
    if !plan.truthy()? {
        return flag(p, false);
    }
    let last = plan.get(c"last")?;
    last.set(c"consumedAt", iso(p.get(c"clock")?.call_plain(&[])?)?)?;
    session.assign(c"lastCliHandoff", last)?;
    session.delete(c"pendingCliHandoff")?;
    call(o, c"rememberActiveCliState", &[session])?;
    call(
        o,
        c"saveBestEffort",
        &[text(p, "runtime.consume-cli-handoff")?],
    )?;
    call(o, c"chatBroadcast", &[id, plan.get(c"event")?])?;
    flag(p, true)
}
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let error = |reason: &str| ports.type_error(&format!("[cli-switch-runtime] {reason}"));
    if !object(options)? {
        return Err(error("options are required"));
    }
    if !callable(options.get(c"records")?.optional(c"get")?)? {
        return Err(error("records map is required"));
    }
    if !callable(options.get(c"sessionPersistence")?.optional(c"mutate")?)? {
        return Err(error("sessionPersistence.mutate is required"));
    }
    if !options.get(c"supportedClis")?.is_array()? {
        return Err(error("supportedClis array is required"));
    }
    for key in [
        "getProviderDefaults",
        "codexDefaultReasoningLevel",
        "getHistory",
        "buildHandoffCheckpoint",
        "activateCliState",
        "rememberActiveCliState",
        "ensureCliStates",
        "cliStateSummary",
        "gitWorktreeSnapshot",
        "cwdForSession",
        "getChatStream",
        "hasLiveBackgroundTasks",
        "cancelClassify",
        "assignKillReason",
        "finishProviderAttempt",
        "appendMessage",
        "appendEvent",
        "chatBroadcast",
        "workspaceBroadcast",
        "saveBestEffort",
        "cliAvailabilitySummary",
        "sessionProviderName",
        "sessionProviderBaseUrl",
        "effectiveSessionModel",
        "effectiveSessionEffort",
        "serializeSubagent",
        "clearReplay",
    ] {
        if !callable(options.get_key(text(ports, key)?)?)? {
            return Err(error(&format!("{key} is required")));
        }
    }
    if !callable(options.get(c"chatSessions")?.optional(c"get")?)? {
        return Err(error("chatSessions map is required"));
    }
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("options", options),
            (
                "clock",
                or(
                    options.get(c"clock")?,
                    ports.global()?.get(c"Date")?.get(c"now")?,
                )?,
            ),
        ],
    )?;
    let ops = defaulted_methods(
        p,
        &[
            ("sessionFacts", 1, 1, |_, a| facts(a[0])),
            ("viewFacts", 1, 1, |p, a| view(p, a[0])),
            ("call", 2, 2, |_, a| core(&s(a[0])?, a[1])),
            ("configurationBusy", 1, 1, |p, a| config_busy(p, a[0])),
            ("cliSwitchBusyState", 1, 1, |p, a| busy(p, a[0], false)),
            ("cliSwitchDefaults", 1, 1, |p, a| defaults(p, a[0])),
            ("followSubagentDefault", 2, 2, |p, a| {
                subagent::follow(p, a[0], a[1])
            }),
            ("consumePendingCliHandoff", 1, 1, |p, a| consume(p, a[0])),
            ("performCliSwitch", 2, 3, |p, a| {
                effects::perform(p, a[0], a[1], default_object(a[2])?)
            }),
            ("responseBody", 2, 3, |p, a| {
                let o = opts(p)?;
                let extra = default_object(a[2])?;
                let f = if eq(a[0], "noop")? {
                    fields(p, &[("session", facts(a[1])?)])?
                } else {
                    view(p, a[1])?
                };
                f.set(c"mode", a[0])?;
                f.set(c"cliStates", call(o, c"cliStateSummary", &[a[1]])?)?;
                f.set(
                    c"cliAvailability",
                    if own(extra, text(p, "cliAvailability")?)? {
                        extra.get(c"cliAvailability")?
                    } else {
                        call(o, c"cliAvailabilitySummary", &[])?
                    },
                )?;
                f.spread_from(extra)?;
                core("response", f)
            }),
        ],
    )?;
    call(ports, c"mountHost", &[options, ops])
}
#[napi]
pub fn cli_switch_ports_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("cliHandoffSummary", 1, |p, a| {
                core(
                    "handoffSummary",
                    fields(p, &[("handoff", a[0].optional(c"pendingCliHandoff")?)])?,
                )
            }),
            ("createCliSwitchRuntime", 1, |p, a| create(p, a[0])),
        ],
    )?;
    api.set(c"OFFICIAL_INSTALL_SPECS", p.get(c"installSpecs")?)?;
    Ok(api.raw())
}
