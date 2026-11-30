//! Capture and restore a live session around the existing CLI-switch policy kernel.
use crate::{cli_switch::checkpoint_live, event_push_ports::util::*};
use multicc_core::cli_switch;
use napi_derive::napi;

fn kernel<'a>(name: &str, input: L<'a>) -> Result<L<'a>> {
    let result =
        cli_switch::request(name, &s(stringify(input)?)?).map_err(napi::Error::from_reason)?;
    let result = parse(text(input, &result)?)?;
    if !result.get(c"ok")?.truthy()? {
        return Err(error_value(input, &s(result.get(c"error")?.get(c"message")?)?)?.throw_error());
    }
    result.get(c"value")
}
fn supported_cli(p: L<'_>, cli: L<'_>) -> Result<bool> {
    contains(p.get(c"supported")?, string(fallback(cli, "".into())?)?)
}
fn lane(session: L<'_>) -> Result<L<'_>> {
    fallback(session.get(c"cli")?, "claude".into())
}
fn eligible(p: L<'_>, session: L<'_>) -> Result<bool> {
    Ok(session.optional(c"kind")?.is_string("chat")?
        && (supported_cli(p, lane(session)?)?
            || call(root(p)?, c"isDeprecated", &[session.get(c"cli")?])?.truthy()?))
}
fn timestamp(v: L<'_>) -> Result<L<'_>> {
    if v.undefined()? {
        date_now(v)
    } else {
        Ok(v)
    }
}
fn selection<'a>(p: L<'a>, value: L<'a>, cli: L<'a>) -> Result<L<'a>> {
    let candidates = value.optional(c"candidates")?;
    let flags = array(p)?;
    if candidates.is_array()? {
        for i in 0..length(candidates)? {
            let candidate = candidates.element(i)?;
            let id = if candidate.truthy()? {
                candidate.get(c"providerId")?
            } else {
                candidate
            };
            let vendor = call(root(p)?, c"nativeVendorOf", &[id])?;
            let native = (vendor.truthy()? && vendor.get(c"cli")?.equals(cli)?)
                || (cli.is_string("opencode")?
                    && !call(root(p)?, c"nativeOpenCodeId", &[id])?.equals(null(p)?)?);
            push(flags, flag(p, native)?)?;
        }
    }
    Ok(flags)
}
fn snapshot<'a>(p: L<'a>, session: L<'a>, cli: L<'a>, now: L<'a>) -> Result<L<'a>> {
    let providerless = has(p.get(c"providerless")?, cli)?;
    let snapshot = pick(
        session,
        &[
            c"cliSessionId",
            c"_streamSessionId",
            c"model",
            c"effort",
            c"claudeWorkflow",
            c"provider",
            c"providerSelection",
            c"subagent",
            c"agent",
            c"reportedModel",
        ],
    )?;
    kernel(
        "activeState",
        fields(
            p,
            &[
                ("session", snapshot),
                ("now", now),
                ("providerless", flag(p, providerless)?),
                (
                    "selectionFlags",
                    if providerless {
                        selection(p, session.get(c"providerSelection")?, cli)?
                    } else {
                        array(p)?
                    },
                ),
            ],
        )?,
    )
}
fn ensure<'a>(p: L<'a>, session: L<'a>, now: L<'a>) -> Result<bool> {
    if !eligible(p, session)? {
        return Ok(false);
    }
    let repaired = call(root(p)?, c"repairZcodeSessionState", &[session])?.truthy()?;
    let mut states = session.get(c"cliStates")?;
    let before = stringify(or(states, null(p)?)?)?;
    if !object(states)? || states.is_array()? {
        states = obj(p)?;
        session.assign(c"cliStates", states)?;
    }
    let cli = lane(session)?;
    let old = states.get_key(cli)?;
    let previous = if object(old)? { old } else { obj(p)? };
    let value = merged(
        p,
        &[
            previous,
            snapshot(p, session, cli, or(previous.get(c"updatedAt")?, now)?)?,
        ],
    )?;
    states.set_key(cli, value)?;
    Ok(repaired || !before.equals(stringify(states)?)?)
}
fn remember<'a>(p: L<'a>, session: L<'a>, now: L<'a>) -> Result<L<'a>> {
    if !eligible(p, session)? {
        return null(p);
    }
    ensure(p, session, now)?;
    let cli = lane(session)?;
    let states = session.get(c"cliStates")?;
    let state = merged(p, &[states.get_key(cli)?, snapshot(p, session, cli, now)?])?;
    states.set_key(cli, state)?;
    Ok(state)
}
// Strict-mode delete rejects a non-configurable property or a proxy that refuses removal.
fn strict_delete<'a>(owner: L<'a>, key: L<'a>) -> Result<()> {
    if !call(
        owner.global()?.get(c"Reflect")?,
        c"deleteProperty",
        &[owner, key],
    )?
    .truthy()?
    {
        return Err(owner.type_error("Cannot delete non-configurable CLI state property"));
    }
    Ok(())
}
fn activate<'a>(p: L<'a>, session: L<'a>, cli: L<'a>, opt: L<'a>) -> Result<L<'a>> {
    if !session.truthy()? {
        return Err(error_value(p, "session required")?.throw_error());
    }
    if !supported_cli(p, cli)? {
        return Err(error_value(p, "unsupported cli")?.throw_error());
    }
    let mut now = opt.get(c"now")?;
    if !now.truthy()? {
        now = date_now(p)?
    }
    let from = lane(session)?;
    remember(p, session, now)?;
    let states = session.get(c"cliStates")?;
    let fresh = opt.get(c"fresh")?.is_true()?;
    if fresh {
        strict_delete(states, cli)?;
    }
    let existing = states.get_key(cli)?;
    let existing = if object(existing)? {
        existing
    } else {
        null(p)?
    };
    let ran = existing.truthy()?
        && (existing.get(c"cliSessionId")?.truthy()?
            || existing.get(c"streamSessionId")?.truthy()?)
        && !fresh
        && callable(opt.get(c"nativeSessionExists")?)?;
    let exists = if ran {
        p.catch(|| call(opt, c"nativeSessionExists", &[cli, existing]))?
            .unwrap_or(null(p)?)
    } else {
        null(p)?
    };
    let defaults = pick(
        opt.get(c"defaults")?,
        &[c"model", c"effort", c"provider", c"subagent", c"agent"],
    )?;
    let plan = kernel(
        "activate",
        fields(
            p,
            &[
                ("now", now),
                ("targetCli", cli),
                ("fresh", flag(p, fresh)?),
                ("kind", session.get(c"kind")?),
                (
                    "residentTarget",
                    flag(
                        p,
                        call(root(p)?, c"isResidentSession", &[cli, session])?.truthy()?,
                    )?,
                ),
                (
                    "existing",
                    if existing.truthy()? {
                        spread(existing)?
                    } else {
                        existing
                    },
                ),
                ("probeRan", flag(p, ran)?),
                ("probeExists", exists),
                ("defaults", defaults),
                (
                    "providerlessTarget",
                    flag(p, has(p.get(c"providerless")?, cli)?)?,
                ),
                (
                    "existingSelectionFlags",
                    selection(p, existing.optional(c"providerSelection")?, cli)?,
                ),
                ("currentEpoch", session.get(c"cliSwitchEpoch")?),
            ],
        )?,
    )?;
    let f = plan.get(c"fields")?;
    session.assign(c"cli", cli)?;
    session.assign(c"cliSessionId", f.get(c"cliSessionId")?)?;
    if f.get(c"hasStreamSessionId")?.truthy()? {
        session.assign(c"_streamSessionId", f.get(c"streamSessionId")?)?
    } else {
        strict_delete(session, text(p, "_streamSessionId")?)?
    }
    for k in [
        c"model",
        c"effort",
        c"claudeWorkflow",
        c"provider",
        c"providerSelection",
        c"subagent",
        c"agent",
        c"reportedModel",
        c"streaming",
        c"cliSwitchEpoch",
    ] {
        let v = f.get(k)?;
        if (k == c"claudeWorkflow" && v.undefined()?)
            || (k == c"reportedModel" && !f.get(c"hasReportedModel")?.truthy()?)
        {
            strict_delete(session, text(p, k.to_str().expect("static field"))?)?
        } else {
            session.assign(k, v)?
        }
    }
    let entry = plan.get(c"entry")?;
    states.set_key(cli, entry)?;
    fields(
        p,
        &[
            ("fromCli", from),
            ("toCli", cli),
            ("reused", plan.get(c"reused")?),
            ("staleNativeSessionId", plan.get(c"staleNativeSessionId")?),
            ("state", states.get_key(cli)?),
        ],
    )
}
fn clear_states<'a>(p: L<'a>, session: L<'a>, now: L<'a>) -> Result<L<'a>> {
    if !session.optional(c"kind")?.is_string("chat")? {
        return num(p, 0.);
    }
    ensure(p, session, now)?;
    let states = session.get(c"cliStates")?;
    let plan = kernel("clearPlan", fields(p, &[("cliStates", states)])?)?;
    plan.get(c"states")?.for_each(|entry| {
        let state = states.get_key(entry.get(c"cli")?)?;
        state.assign(c"cliSessionId", null(p)?)?;
        state.assign(c"streamSessionId", null(p)?)?;
        state.assign(c"updatedAt", now)
    })?;
    session.assign(c"cliSessionId", null(p)?)?;
    strict_delete(session, text(p, "_streamSessionId")?)?;
    plan.get(c"cleared")
}
fn checkpoint<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let now = timestamp(o.get(c"now")?)?;
    let built = checkpoint_live(
        o.get(c"session")?,
        o.get(c"history")?,
        o.get(c"excludeTurnId")?,
        o.get(c"maxMessages")?,
        o.get(c"maxChars")?,
    )?;
    fields(
        p,
        &[
            ("version", num(p, 1.)?),
            ("createdAt", iso(now)?),
            ("fromCli", o.get(c"fromCli")?),
            ("toCli", o.get(c"toCli")?),
            ("task", built.get(c"task")?),
            ("git", or(o.get(c"git")?, null(p)?)?),
            ("transcript", built.get(c"transcript")?),
        ],
    )
}
#[napi]
pub fn cli_switch_state_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let supported = strings(ports, &cli_switch::SUPPORTED_CHAT_CLIS)?.freeze()?;
    let providerless = call(ports, c"providerlessClis", &[])?;
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("supported", supported),
            ("providerless", providerless),
            ("providerlessList", list(providerless)?.freeze()?),
        ],
    )?;
    let api = defaulted_methods(
        p,
        &[
            ("supportedCli", 1, 1, |p, a| {
                flag(p, supported_cli(p, a[0])?)
            }),
            ("ensureCliStates", 1, 2, |p, a| {
                flag(p, ensure(p, a[0], timestamp(a[1])?)?)
            }),
            ("rememberActiveCliState", 1, 2, |p, a| {
                remember(p, a[0], timestamp(a[1])?)
            }),
            ("activateCliState", 2, 3, |p, a| {
                activate(p, a[0], a[1], default_object(a[2])?)
            }),
            ("stateSummary", 1, 1, |p, a| {
                let states = a[0].optional(c"cliStates")?;
                if !object(states)? {
                    return obj(p);
                }
                kernel(
                    "stateSummary",
                    fields(
                        p,
                        &[
                            ("cliStates", states),
                            ("providerlessClis", p.get(c"providerlessList")?),
                        ],
                    )?,
                )
            }),
            ("clearAllNativeCliStates", 1, 2, |p, a| {
                clear_states(p, a[0], timestamp(a[1])?)
            }),
            ("buildHandoffCheckpoint", 1, 1, |p, a| checkpoint(p, a[0])),
            ("renderHandoffPrompt", 1, 1, |p, a| {
                kernel("renderPrompt", fields(p, &[("handoff", a[0])])?)
            }),
            ("messageText", 1, 1, |p, a| {
                kernel("messageText", fields(p, &[("message", a[0])])?)
            }),
        ],
    )?;
    api.set(c"SUPPORTED_CHAT_CLIS", supported)?;
    Ok(api.raw())
}
