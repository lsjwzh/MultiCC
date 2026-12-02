//! Live callbacks that coordinate the native owners used by the compatibility host.
use crate::{host_api::*, js_iteration::IteratorRecord};
use napi_derive::napi;

#[napi]
pub fn host_turn_heartbeat(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onHeartbeat", 1, 1, |p, a| {
        let event = a[0];
        let session = event.get(c"sessionId")?;
        let turn = event.get(c"turnId")?;
        let active = call(p.get(c"chatSessions")?, c"get", &[session])?;
        if !active.truthy()?
            || !active.get(c"isStreaming")?.truthy()?
            || !active
                .get(c"_activeTurn")?
                .optional(c"turnId")?
                .equals(turn)?
        {
            p.get(c"stop")?.call_plain(&[session, turn])?;
            return undef(p);
        }
        let metrics = p.get(c"metrics")?;
        call(
            metrics,
            c"inc",
            &[text(p, "multicc_chat_progress_heartbeats_total")?],
        )?;
        let seconds = num(p, event.get(c"silentMs")?.explicit_number()? / 1000.)?;
        let rounded = call(p.global()?.get(c"Math")?, c"round", &[seconds])?;
        call(
            metrics,
            c"set",
            &[text(p, "multicc_chat_silent_turn_seconds")?, rounded],
        )?;
        call(
            p.get(c"logger")?,
            c"info",
            &[text(p, "chat_progress_heartbeat")?, event],
        )?;
        let phase = event.get(c"phase")?;
        let outward = fields(p, &[])?;
        outward.spread_from(event)?;
        outward.delete(c"phase")?;
        outward.define_key(text(p, "type")?, text(p, "progress_heartbeat")?)?;
        outward.define_key(text(p, "heartbeatPhase")?, phase)?;
        p.get(c"chatBroadcast")?.call_plain(&[session, outward])?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_mark_migrated_sessions(
    env: Env,
    state: Unknown<'_>,
    records: Unknown<'_>,
) -> Result<()> {
    let records = L::new(&env, records);
    if records.get(c"loadMigrated")?.truthy()? {
        L::new(&env, state).assign(c"needsSave", flag(records, true)?)?;
    }
    Ok(())
}

#[napi]
pub fn host_normalize_boot_sessions(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let records = p.get(c"records")?;
    let state = p.get(c"state")?;
    let iterator = call(records, c"values", &[])?;
    IteratorRecord::open(iterator, c"session values are not iterable", || {
        p.global()?.get(c"Symbol")?.get(c"iterator")
    })?
    .for_each(|session| {
        let official = p
            .get(c"normalizeOfficialSessionReferences")?
            .call_plain(&[session, p.get(c"normalizeOfficialProviderId")?])?;
        if official.truthy()? {
            state.assign(c"needsSave", flag(p, true)?)?;
        }
        if p.get(c"ensureCliStates")?
            .call_plain(&[session])?
            .truthy()?
        {
            state.assign(c"needsSave", flag(p, true)?)?;
        }
        Ok(())
    })
}

fn ignore_rejection<'a>(p: L<'a>, pending: L<'a>) -> Result<L<'a>> {
    call(
        pending,
        c"catch",
        &[function(p, "ignoreFailure", 0, 0, |p, _| undef(p))?],
    )?;
    undef(p)
}

fn proxy_usage<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let tagged = call(p.get(c"attemptRuntime")?, c"attributeProxyUsage", &[event])?;
    let recorded = if tagged.get(c"routeAttribution")?.is_string("exact")?
        || tagged.get(c"producerBound")?.is_true()?
    {
        true
    } else {
        let kind = event.get(c"roleKind")?;
        let role = if kind.truthy()? {
            kind
        } else {
            fallback(event.get(c"role")?, V::from("main"))?
        };
        !call(string(role)?, c"toLowerCase", &[])?.is_string("main")?
    };
    if recorded {
        p.get(c"recordUsageObserved")?.call_plain(&[tagged])?;
    }
    undef(p)
}

fn proxy_outcome<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let outcome = call(p.get(c"attemptRuntime")?, c"observeProxyOutcome", &[event])?;
    p.get(c"recoverModelTimeout")?.call_plain(&[fields(
        p,
        &[
            ("event", event),
            ("outcome", outcome),
            ("chatSessions", p.get(c"chatSessions")?),
            ("chatStream", p.get(c"getChatStream")?.call_plain(&[])?),
        ],
    )?])?;
    if !outcome.get(c"accepted")?.truthy()? {
        return undef(p);
    }
    let failure = outcome.get(c"failure")?;
    if !failure.optional(c"httpStatus")?.is_number(429.)? {
        return undef(p);
    }
    let info = fields(
        p,
        &[
            ("sessionId", event.get(c"sessionId")?),
            ("providerId", failure.get(c"providerId")?),
            ("category", text(p, "rate_limit")?),
            ("httpStatus", num(p, 429.)?),
            ("rejection", failure.get(c"rejection")?),
        ],
    )?;
    let pending = call(p.get(c"limitRecorder")?, c"recordProviderFailure", &[info])?;
    ignore_rejection(p, resolved(pending)?)
}

fn proxy_activity<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let event = a[0];
    let bound = call(p.get(c"attemptRuntime")?, c"onProxyActivity", &[event])?;
    if bound.truthy()? {
        let projected = fields(p, &[])?;
        projected.spread_from(event)?;
        projected.define_key(text(p, "sessionId")?, bound.get(c"sessionId")?)?;
        call(
            p.get(c"livenessRuntime")?,
            c"recordProxyActivity",
            &[projected],
        )?;
    }
    undef(p)
}

#[napi]
pub fn host_proxy_event_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(
        p,
        &[
            ("onUsageObserved", 1, proxy_usage),
            ("onProxyOutcome", 1, proxy_outcome),
            ("onActivity", 1, proxy_activity),
        ],
    )?
    .raw())
}

fn register_history<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let value = a[0];
    if value.truthy()? && value.get(c"ok")?.truthy()? && value.get(c"id")?.truthy()? {
        let history = p.get(c"getHistoryRuntime")?.call_plain(&[])?;
        if history.truthy()? {
            call(history, c"registerSession", &[value.get(c"id")?])?;
        }
    }
    Ok(value)
}

#[napi]
pub fn host_session_record_creator(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "createSessionRecord", 1, 1, |p, a| {
        let create = p.get(c"getCreate")?.call_plain(&[])?;
        let mut input = a[0];
        if object(input)? && !input.get(c"cli")?.nullish()? {
            let normalized = fields(p, &[])?;
            normalized.spread_from(input)?;
            let cli = p.get(c"canonicalCli")?.call_plain(&[input.get(c"cli")?])?;
            normalized.define_key(text(p, "cli")?, cli)?;
            input = normalized;
        }
        let created = create.call_plain(&[input])?;
        if created.truthy()? && callable(created.get(c"then")?)? {
            call(
                created,
                c"then",
                &[function(p, "registerHistory", 1, 1, register_history)?],
            )
        } else {
            register_history(p, &mut [created])
        }
    })?
    .raw())
}

#[napi]
pub fn host_chat_broadcast(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "chatBroadcast", 2, 2, |p, a| {
        let errors = p.get(c"getChatErrors")?.call_plain(&[])?;
        let annotate = errors.get(c"annotate")?;
        let payload = p.get(c"scopeHostProviderEvent")?.call_plain(&[a[1]])?;
        let payload = annotate.call(errors, &[a[0], payload])?;
        call(p.get(c"turnEventJournal")?, c"note", &[a[0], payload])?;
        call(
            p.get(c"bus")?,
            c"emit",
            &[text(p, "chat:stream-progress")?, a[0], payload],
        )?;
        call(
            p.get(c"getTaskContextHost")?.call_plain(&[])?,
            c"broadcast",
            &[a[0], payload],
        )?;
        undef(p)
    })?
    .raw())
}

fn receipt<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let op = a[0];
    let spec = op.optional(c"spec")?;
    let master = spec.optional(c"remoteMasterMachineId")?;
    if !master.truthy()? {
        return undef(p);
    }
    let payload = fields(
        p,
        &[
            ("operationId", op.get(c"id")?),
            ("status", op.get(c"status")?),
            ("terminal", flag(p, true)?),
            ("result", {
                let result = op.get(c"result")?;
                if result.truthy()? && object(result)? {
                    result
                } else {
                    fields(p, &[])?
                }
            }),
            ("lastError", fallback(op.get(c"lastError")?, V::Null)?),
            (
                "settle",
                call(
                    p.global()?,
                    c"Number",
                    &[fallback(op.get(c"resultSettles")?, V::Number(1.))?],
                )?,
            ),
            ("resettle", flag(p, a[1].optional(c"resettle")?.is_true()?)?),
            (
                "targetSessionId",
                fallback(spec.get(c"targetId")?, V::Null)?,
            ),
            (
                "targetLabel",
                fallback(spec.get(c"targetLabel")?, V::from(""))?,
            ),
            ("executionSessionId", {
                let execution = spec.get(c"chatId")?;
                if execution.truthy()? {
                    execution
                } else {
                    fallback(spec.get(c"targetId")?, V::Null)?
                }
            }),
            ("taskId", fallback(spec.get(c"taskId")?, V::Null)?),
            ("completedAt", {
                let completed = op.get(c"completedAt")?;
                if completed.truthy()? {
                    completed
                } else {
                    let updated = op.get(c"updatedAt")?;
                    if updated.truthy()? {
                        updated
                    } else {
                        call(p.global()?.get(c"Date")?, c"now", &[])?
                    }
                }
            }),
        ],
    )?;
    p.call_plain(&[fields(
        p,
        &[
            ("masterMachineId", master),
            ("event", text(p, "receipt")?),
            ("payload", payload),
        ],
    )?])?;
    undef(p)
}

#[napi]
pub fn host_remote_dispatch_receipt(env: Env, notify: Unknown<'_>) -> Result<sys::napi_value> {
    let notify = L::new(&env, notify);
    Ok(function(notify, "onRemoteDispatchSettled", 2, 2, receipt)?.raw())
}

#[napi]
pub fn host_scheduler_events(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onSchedulerEvent", 1, 1, |p, a| {
        let event = a[0];
        if event.optional(c"type")?.is_string("queued_edited")?
            && event.get(c"receiptId")?.truthy()?
            && event.get(c"message")?.kind()? == sys::ValueType::napi_string
        {
            p.catch(|| {
                p.get(c"updateReceiptText")?.call_plain(&[
                    event.get(c"sessionId")?,
                    event.get(c"receiptId")?,
                    event.get(c"message")?,
                ])
            })?;
        }
        p.get(c"onSchedulerEvent")?.call_plain(&[event])?;
        undef(p)
    })?
    .raw())
}
