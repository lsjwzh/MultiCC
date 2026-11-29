//! Structured runner ownership and live signal assessment; silence is not completion.
use super::util::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let defaults = freeze(fields(
        p,
        &[
            ("proxyActiveMs", num(p, 90000.)?),
            ("stallSilentMs", num(p, 180000.)?),
            ("cliRetryBackoffMs", num(p, 30000.)?),
            ("idleRecentMs", num(p, 600000.)?),
        ],
    )?)?;
    let p = copy(p, &[("defaults", defaults)])?;
    let out = defaulted_methods(p, &[("createLivenessRuntime", 0, 1, create)])?;
    out.set(c"LIVENESS_DEFAULTS", defaults)?;
    Ok(out)
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("records", d.get(c"records")?),
            ("chats", d.get(c"chatSessions")?),
            (
                "now",
                with_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "chatStreamStatus",
                with_default(
                    d.get(c"chatStreamStatus")?,
                    function(p, "", 0, 0, |p, _| null(p))?,
                )?,
            ),
            (
                "probeSession",
                with_default(d.get(c"probeSession")?, null(p)?)?,
            ),
            (
                "turnHeartbeatStatus",
                with_default(d.get(c"turnHeartbeatStatus")?, null(p)?)?,
            ),
            (
                "timelineCurrentStage",
                with_default(
                    d.get(c"timelineCurrentStage")?,
                    root(p)?.get(c"turnProgress")?.get(c"currentStage")?,
                )?,
            ),
            (
                "cfg",
                merged(
                    p,
                    &[
                        p.get(c"defaults")?,
                        with_default(d.get(c"thresholds")?, obj(p)?)?,
                    ],
                )?,
            ),
            ("ledger", map(p)?),
        ],
    )?;
    for (key, message) in [
        (
            c"records",
            "[liveness] records must be a map-like session registry",
        ),
        (c"chats", "[liveness] chatSessions must be map-like"),
    ] {
        let v = state.get(key)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(p.type_error(message));
        }
    }
    for name in [
        "now",
        "chatStreamStatus",
        "probeSession",
        "turnHeartbeatStatus",
        "timelineCurrentStage",
    ] {
        let v = state.get_key(text(p, name)?)?;
        if ["probeSession", "turnHeartbeatStatus"].contains(&name) && v.equals(null(p)?)? {
            continue;
        }
        if !callable(v)? {
            return Err(p.type_error(&format!("[liveness] {name} must be a function")));
        }
    }
    let out = defaulted_methods(
        state,
        &[
            ("recordProxyActivity", 1, 1, |p, a| {
                let e = a[0];
                if !e.truthy()? || !e.get(c"sessionId")?.truthy()? {
                    return undef(p);
                }
                let phase = e.get(c"phase")?;
                if !eq(phase, "request")? && !eq(phase, "first_byte")? && !eq(phase, "end")? {
                    return undef(p);
                }
                let at = if finite(e.get(c"at")?)? {
                    e.get(c"at")?
                } else {
                    now(p)?
                };
                put(
                    p.get(c"ledger")?,
                    e.get(c"sessionId")?,
                    fields(
                        p,
                        &[
                            ("phase", phase),
                            ("at", at),
                            ("role", or(e.get(c"role")?, null(p)?)?),
                            ("providerId", or(e.get(c"providerId")?, null(p)?)?),
                        ],
                    )?,
                )?;
                undef(p)
            }),
            ("forget", 1, 1, |p, a| {
                delete(p.get(c"ledger")?, a[0])?;
                undef(p)
            }),
            ("signals", 1, 1, |p, a| signals(p, a[0])),
            ("ownership", 1, 1, |p, a| ownership(p, a[0])),
            ("verdict", 1, 2, |p, a| {
                verdict(p, a[0], with_default(a[1], null(p)?)?)
            }),
            ("probeWouldMatter", 2, 2, |p, a| {
                flag(p, probe_matters(p, a[0], a[1])?)
            }),
            ("assess", 1, 2, |p, a| {
                async_result(p, || assess(p, a[0], default_object(a[1])?))
            }),
        ],
    )?;
    out.set(c"thresholds", state.get(c"cfg")?)?;
    Ok(out)
}
fn state<'a>(p: L<'a>, value: &str, reason: &str) -> Result<L<'a>> {
    fields(
        p,
        &[("state", text(p, value)?), ("reason", text(p, reason)?)],
    )
}
fn safe_status<'a>(p: L<'a>, name: &std::ffi::CStr, id: L<'a>) -> Result<L<'a>> {
    match p.get(name)?.call_plain(&[id]) {
        Ok(v) => or(v, null(p)?),
        Err(e) => {
            caught_value(p, e)?;
            null(p)
        }
    }
}
fn ownership<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let r = get(p.get(c"records")?, id)?;
    if !r.truthy()? {
        return state(p, "unknown", "no_such_session");
    }
    let cs = get(p.get(c"chats")?, id)?;
    if !cs.truthy()? {
        return state(p, "unknown", "no_chat_runtime");
    }
    if cs
        .get(c"_activeRunner")?
        .optional(c"retryPlanned")?
        .truthy()?
    {
        return state(p, "active", "owned_retry_pending");
    }
    if eq(
        or(r.get(c"cli")?, or(cs.get(c"cli")?, null(p)?)?)?,
        "claude",
    )? {
        let stream = safe_status(p, c"chatStreamStatus", id)?;
        if stream.optional(c"busy")?.truthy()? {
            return state(p, "active", "persistent_stream_busy");
        }
        if stream.truthy()? && stream.get(c"busy")?.is_false()? {
            return state(p, "inactive", "persistent_stream_idle");
        }
        return if cs.get(c"isStreaming")?.truthy()? {
            state(p, "unknown", "stream_status_missing")
        } else {
            state(p, "inactive", "no_owned_turn")
        };
    }
    let child = cs.get(c"claudeProc")?;
    if child.truthy()?
        && !child.get(c"killed")?.is_true()?
        && child.get(c"exitCode")?.nullish()?
        && child.get(c"signalCode")?.nullish()?
    {
        return state(p, "active", "owned_process_alive");
    }
    if child.truthy()? {
        return state(p, "inactive", "owned_process_exited");
    }
    if cs.get(c"isStreaming")?.truthy()? {
        state(p, "unknown", "streaming_without_process")
    } else {
        state(p, "inactive", "no_owned_turn")
    }
}
fn age<'a>(p: L<'a>, at: L<'a>, before: L<'a>) -> Result<L<'a>> {
    js_max(p, num(p, 0.)?, num(p, at.number()? - before.number()?)?)
}
fn signals<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let t = now(p)?;
    let cs = or(get(p.get(c"chats")?, id)?, null(p)?)?;
    let stream = safe_status(p, c"chatStreamStatus", id)?;
    let streaming = cs.truthy()? && cs.get(c"isStreaming")?.truthy()?;
    let busy = stream.truthy()? && stream.get(c"busy")?.truthy()?;
    let last = if cs.truthy()? && finite(cs.get(c"lastStreamAt")?)? {
        cs.get(c"lastStreamAt")?
    } else {
        null(p)?
    };
    let start = if cs.truthy()? && finite(cs.get(c"turnStartedAt")?)? {
        cs.get(c"turnStartedAt")?
    } else {
        null(p)?
    };
    let proxy = or(get(p.get(c"ledger")?, id)?, null(p)?)?;
    let proxy_age = if proxy.truthy()? {
        age(p, t, proxy.get(c"at")?)?
    } else {
        null(p)?
    };
    let heartbeat = if p.get(c"turnHeartbeatStatus")?.truthy()? {
        safe_status(p, c"turnHeartbeatStatus", id)?
    } else {
        null(p)?
    };
    let silent = if cs.truthy()? && finite(cs.get(c"heartbeatSilentMs")?)? {
        cs.get(c"heartbeatSilentMs")?
    } else if heartbeat.truthy()? {
        heartbeat.get(c"silentMs")?
    } else if !last.nullish()? && (streaming || busy) {
        age(p, t, last)?
    } else {
        null(p)?
    };
    let pid = if stream.truthy()? && integer(stream.get(c"pid")?)? {
        stream.get(c"pid")?
    } else if cs.truthy()?
        && cs.get(c"claudeProc")?.truthy()?
        && integer(cs.get(c"claudeProc")?.get(c"pid")?)?
    {
        cs.get(c"claudeProc")?.get(c"pid")?
    } else {
        null(p)?
    };
    let stage = if streaming || busy {
        p.get(c"timelineCurrentStage")?.call_plain(&[id, cs, t])?
    } else {
        null(p)?
    };
    let phase = if heartbeat.truthy()? && heartbeat.get(c"phase")?.truthy()? {
        heartbeat.get(c"phase")?
    } else if cs.truthy()?
        && cs.get(c"currentTask")?.truthy()?
        && cs.get(c"currentTask")?.get(c"phase")?.truthy()?
    {
        cs.get(c"currentTask")?.get(c"phase")?
    } else {
        null(p)?
    };
    fields(
        p,
        &[
            ("at", t),
            ("isStreaming", flag(p, streaming)?),
            ("busy", flag(p, busy)?),
            ("pid", pid),
            (
                "stage",
                if stage.truthy()? {
                    stage.get(c"stage")?
                } else {
                    null(p)?
                },
            ),
            (
                "stageAgeMs",
                if stage.truthy()? {
                    stage.get(c"ageMs")?
                } else {
                    null(p)?
                },
            ),
            (
                "stagePrecise",
                if stage.truthy()? {
                    stage.get(c"precise")?
                } else {
                    null(p)?
                },
            ),
            ("lastStreamAt", last),
            ("turnStartedAt", start),
            ("heartbeatSilentMs", silent),
            ("silentMs", silent),
            (
                "proxyPhase",
                if proxy.truthy()? {
                    proxy.get(c"phase")?
                } else {
                    null(p)?
                },
            ),
            ("proxyAgeMs", proxy_age),
            (
                "toolKind",
                if heartbeat.truthy()? {
                    coalesce(heartbeat.get(c"safeToolKind")?, null(p)?)?
                } else {
                    null(p)?
                },
            ),
            ("phase", phase),
        ],
    )
}
fn active<'a>(p: L<'a>, sig: L<'a>) -> Result<bool> {
    Ok(!sig.get(c"proxyAgeMs")?.nullish()?
        && !eq(sig.get(c"proxyPhase")?, "end")?
        && sig.get(c"proxyAgeMs")?.number()? <= p.get(c"cfg")?.get(c"proxyActiveMs")?.number()?)
}
fn result<'a>(p: L<'a>, value: &str, reason: L<'a>, sig: L<'a>, probe: L<'a>) -> Result<L<'a>> {
    let out = fields(p, &[("state", text(p, value)?), ("reason", reason)])?;
    out.spread_from(sig)?;
    out.set(c"probe", probe)?;
    Ok(out)
}
fn verdict<'a>(p: L<'a>, id: L<'a>, probe: L<'a>) -> Result<L<'a>> {
    if !get(p.get(c"records")?, id)?.truthy()? {
        return state(p, "unknown", "no_such_session");
    }
    let sig = signals(p, id)?;
    let cfg = p.get(c"cfg")?;
    let in_flight = sig.get(c"isStreaming")?.truthy()? || sig.get(c"busy")?.truthy()?;
    let proxy_active = active(p, sig)?;
    let outbound = probe.truthy()? && probe.get(c"hasOutboundConnection")?.truthy()?;
    let growing = probe.truthy()? && probe.get(c"rolloutGrowing")?.truthy()?;
    if proxy_active {
        return result(
            p,
            "working",
            cat(p, &[text(p, "proxy_")?, sig.get(c"proxyPhase")?])?,
            sig,
            probe,
        );
    }
    if in_flight {
        let silent = sig.get(c"heartbeatSilentMs")?;
        if !silent.nullish()?
            && silent.number()? >= cfg.get(c"stallSilentMs")?.number()?
            && !outbound
            && !growing
        {
            return result(
                p,
                "stalled",
                cat(
                    p,
                    &[
                        text(p, "silent_")?,
                        call(
                            p.global()?.get(c"Math")?,
                            c"round",
                            &[num(p, silent.number()? / 1000.)?],
                        )?,
                        text(p, "s")?,
                    ],
                )?,
                sig,
                probe,
            );
        }
        let retry = if eq(sig.get(c"proxyPhase")?, "end")?
            && !sig.get(c"proxyAgeMs")?.nullish()?
            && sig.get(c"proxyAgeMs")?.number()? >= cfg.get(c"cliRetryBackoffMs")?.number()?
            && !silent.nullish()?
            && silent.number()? >= cfg.get(c"cliRetryBackoffMs")?.number()?
            && sig.get(c"toolKind")?.nullish()?
            && !eq(sig.get(c"phase")?, "tool")?
        {
            sig.get(c"proxyAgeMs")?
        } else {
            null(p)?
        };
        let reason = if !retry.nullish()? {
            text(p, "awaiting_cli_retry")?
        } else if sig.get(c"phase")?.truthy()? {
            cat(p, &[text(p, "turn_")?, sig.get(c"phase")?])?
        } else {
            text(
                p,
                if outbound {
                    "outbound_connection"
                } else {
                    "in_flight"
                },
            )?
        };
        let out = result(p, "working", reason, sig, probe)?;
        out.set(c"awaitingRetryMs", retry)?;
        return Ok(out);
    }
    if (outbound || growing) && !eq(ownership(p, id)?.get(c"reason")?, "persistent_stream_idle")? {
        return result(
            p,
            "working",
            text(
                p,
                if outbound {
                    "outbound_connection"
                } else {
                    "rollout_growing"
                },
            )?,
            sig,
            probe,
        );
    }
    let last = js_max(
        p,
        or(sig.get(c"lastStreamAt")?, num(p, 0.)?)?,
        if !sig.get(c"proxyAgeMs")?.nullish()? {
            num(
                p,
                sig.get(c"at")?.number()? - sig.get(c"proxyAgeMs")?.number()?,
            )?
        } else {
            num(p, 0.)?
        },
    )?
    .number()?;
    let recent =
        last > 0. && sig.get(c"at")?.number()? - last <= cfg.get(c"idleRecentMs")?.number()?;
    result(
        p,
        "idle",
        text(
            p,
            if recent {
                "recent_activity"
            } else {
                "no_recent_activity"
            },
        )?,
        sig,
        probe,
    )
}
fn probe_matters<'a>(p: L<'a>, id: L<'a>, sig: L<'a>) -> Result<bool> {
    if active(p, sig)? {
        return Ok(false);
    }
    if sig.get(c"isStreaming")?.truthy()? || sig.get(c"busy")?.truthy()? {
        let silent = sig.get(c"heartbeatSilentMs")?;
        if !silent.nullish()?
            && silent.number()? >= p.get(c"cfg")?.get(c"stallSilentMs")?.number()?
        {
            return Ok(true);
        }
        return Ok(!sig.get(c"phase")?.truthy()?);
    }
    Ok(!eq(
        ownership(p, id)?.get(c"reason")?,
        "persistent_stream_idle",
    )?)
}
fn assess<'a>(p: L<'a>, id: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let probe = p.get(c"probeSession")?;
    if with_default(opts.get(c"probe")?, flag(p, !probe.equals(null(p)?)?)?)?.truthy()?
        && probe.truthy()?
        && get(p.get(c"records")?, id)?.truthy()?
    {
        let sig = signals(p, id)?;
        if probe_matters(p, id, sig)? {
            let state = copy(p, &[("id", id)])?;
            let work = recover(
                async_result(p, || probe.call_plain(&[id, sig]))?,
                p,
                |p, _| null(p),
            )?;
            return then(work, state, |p, a| verdict(p, p.get(c"id")?, a[0]));
        }
    }
    verdict(p, id, null(p)?)
}
