//! Token accounting composition. Rust owns normalization, attribution, commit
//! ordering, history seeding and reconciliation. Injected filesystem/atomic-write,
//! tracker, repository and broadcast handles preserve the existing synchronous
//! host contracts. Remove these ports when their live host owners move to Rust;
//! no accounting policy remains in the Node binding.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const MAX: f64 = 9_007_199_254_740_991.0;
fn native(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"native")
}
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn dep<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(deps(p)?, k, a)
}
fn record(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? && !v.is_array()? {
        Ok(v)
    } else {
        obj(v)
    }
}
fn count<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    coalesce(
        call(native(p)?, c"normalizedUsageTokenCount", &[v])?,
        num(p, 0.0)?,
    )
}
fn n<'a>(p: L<'a>, v: L<'a>) -> Result<f64> {
    count(p, v)?.number()
}
fn parts<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let v = or(v, obj(p)?)?;
    call(
        native(p)?,
        c"usageTokenComponents",
        &[
            v.get(c"input_tokens")?,
            v.get(c"cache_read_input_tokens")?,
            v.get(c"cache_creation_input_tokens")?,
            v.get(c"output_tokens")?,
        ],
    )
}
fn aggregate<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let b = record(v)?;
    let input = count(
        p,
        if b.get(c"consumedInputTokens")?.nullish()? {
            b.get(c"inputTokens")?
        } else {
            b.get(c"consumedInputTokens")?
        },
    )?;
    let known = b.get(c"breakdownKnown")?;
    let known = if known.kind()? == sys::ValueType::napi_boolean {
        known
    } else {
        let mut found = false;
        for k in ["freshInputTokens", "cacheReadTokens", "cacheWriteTokens"] {
            if own(b, text(p, k)?)? {
                found = true;
                break;
            }
        }
        flag(p, found)?
    };
    let out = copy(b, &[("inputTokens", input), ("consumedInputTokens", input)])?;
    for k in [c"freshInputTokens", c"cacheReadTokens", c"cacheWriteTokens"] {
        out.set(k, count(p, b.get(k)?)?)?;
    }
    out.set(c"breakdownKnown", known)?;
    for k in [c"outputTokens", c"turnCount"] {
        out.set(k, count(p, b.get(k)?)?)?;
    }
    Ok(out)
}
fn updated<'a>(p: L<'a>, v: L<'a>, parts: L<'a>) -> Result<L<'a>> {
    let b = aggregate(p, v)?;
    call(
        p.global()?.get(c"Object")?,
        c"assign",
        &[b, call(native(p)?, c"advanceUsageBucket", &[b, parts])?],
    )
}
fn ledger<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let out = obj(p)?;
    entries(record(v)?)?.for_each(|entry| {
        let b = entry.element(1)?;
        if b.truthy()? && object(b)? && !b.is_array()? {
            out.set_key(entry.element(0)?, aggregate(p, b)?)?;
        }
        Ok(())
    })?;
    Ok(out)
}
fn window<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let b = record(v)?;
    let out = spread(b)?;
    for k in [
        c"inputTokens",
        c"consumedInputTokens",
        c"freshInputTokens",
        c"cacheReadTokens",
        c"cacheWriteTokens",
        c"outputTokens",
        c"turnCount",
    ] {
        if own(b, text(p, k.to_str().unwrap())?)? {
            out.set(k, count(p, b.get(k)?)?)?;
        }
    }
    if out.get(c"consumedInputTokens")?.nullish()? && !out.get(c"inputTokens")?.nullish()? {
        out.set(c"consumedInputTokens", out.get(c"inputTokens")?)?;
    }
    if out.get(c"inputTokens")?.nullish()? && !out.get(c"consumedInputTokens")?.nullish()? {
        out.set(c"inputTokens", out.get(c"consumedInputTokens")?)?;
    }
    Ok(out)
}
fn local_date(d: L<'_>) -> Result<L<'_>> {
    let year = string(call(d, c"getFullYear", &[])?)?;
    let month = call(
        string(num(d, call(d, c"getMonth", &[])?.number()? + 1.0)?)?,
        c"padStart",
        &[num(d, 2.0)?, text(d, "0")?],
    )?;
    let day = call(
        string(call(d, c"getDate", &[])?)?,
        c"padStart",
        &[num(d, 2.0)?, text(d, "0")?],
    )?;
    cat(d, &[year, text(d, "-")?, month, text(d, "-")?, day])
}
fn read<'a>(p: L<'a>, file: &CStr) -> Result<L<'a>> {
    Ok(p.catch(|| {
        parse(call(
            p.get(c"fs")?,
            c"readFileSync",
            &[deps(p)?.get(file)?, text(p, "utf8")?],
        )?)
    })?
    .unwrap_or(obj(p)?))
}
fn failure<'a>(p: L<'a>, event: &str, e: napi::Error) -> Result<()> {
    let error = caught_value(p, e)?;
    let code = error.optional(c"code")?;
    let valid = code.kind()? == sys::ValueType::napi_string && matches(code, "^[A-Z0-9_]{1,64}$")?;
    emit_log(
        p,
        c"error",
        event,
        fields(
            p,
            &[("code", if valid { code } else { text(p, "UNKNOWN")? })],
        )?,
    )
}
fn emit_log<'a>(p: L<'a>, level: &CStr, event: &str, detail: L<'a>) -> Result<()> {
    let logger = p.get(c"logger")?;
    if logger.truthy()? && callable(logger.get(level)?)? {
        call(logger, level, &[text(p, event)?, detail])?;
    }
    Ok(())
}
fn persisted<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    get(deps(p)?.get(c"persistedSessions")?, id)
}
fn provider<'a>(p: L<'a>, id: L<'a>, attribution: L<'a>) -> Result<L<'a>> {
    let stored = persisted(p, id)?;
    let explicit = attribution.get(c"providerId")?;
    if explicit.truthy()? {
        return Ok(explicit);
    }
    or(
        if stored.truthy()? {
            stored.get(c"provider")?
        } else {
            stored
        },
        text(p, "_default_")?,
    )
}
fn date(p: L<'_>) -> Result<L<'_>> {
    let now = p.get(c"now")?;
    let d = now.call_plain(&[])?;
    let ctor = p.global()?.get(c"Date")?;
    local_date(if d.instance_of(ctor)? {
        d
    } else {
        ctor.construct(&[d])?
    })
}
fn daily<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let attribution = with_default(a[2], obj(p)?)?;
    let parts = parts(p, a[1])?;
    if parts.get(c"consumedInputTokens")?.number()? + parts.get(c"outputTokens")?.number()? == 0.0 {
        return flag(p, true);
    }
    let provider = provider(p, a[0], attribution)?;
    let key = date(p)?;
    let data = record(read(p, c"tokenDailyFile")?)?;
    let day = record(data.get_key(key)?)?;
    day.set_key(provider, updated(p, day.get_key(provider)?, parts)?)?;
    data.set_key(key, day)?;
    match dep(
        p,
        c"atomicWriteJson",
        &[deps(p)?.get(c"tokenDailyFile")?, data],
    ) {
        Ok(_) => flag(p, true),
        Err(e) => {
            failure(p, "token_daily_write_failed", e)?;
            flag(p, false)
        }
    }
}
fn accumulate<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let attribution = with_default(a[2], obj(p)?)?;
    if !a[1].truthy()? {
        return flag(p, true);
    }
    if parts(p, a[1])?.get(c"consumedInputTokens")?.number()? + n(p, a[1].get(c"output_tokens")?)?
        == 0.0
    {
        return flag(p, true);
    }
    let parts = parts(p, a[1])?;
    if parts.get(c"consumedInputTokens")?.number()? > 100_000_000.0 {
        let detail = fields(p, &[("sessionId", slice(string(a[0])?, 0.0, Some(128.0))?)])?;
        for k in [
            c"consumedInputTokens",
            c"freshInputTokens",
            c"cacheReadTokens",
            c"cacheWriteTokens",
        ] {
            detail.set(k, parts.get(k)?)?;
        }
        emit_log(p, c"warn", "token_usage_large_event", detail)?;
    }
    let data = ledger(p, record(read(p, c"tokenUsageFile")?)?)?;
    let current = updated(p, data.get_key(a[0])?, parts)?;
    let provider = provider(p, a[0], attribution)?;
    let by = record(current.get(c"byProvider")?)?;
    let updated_provider = updated(p, by.get_key(provider)?, parts)?;
    let by = spread(by)?;
    by.define_key(provider, updated_provider)?;
    current.set(c"byProvider", by)?;
    data.set_key(a[0], current)?;
    if let Err(e) = dep(
        p,
        c"atomicWriteJson",
        &[deps(p)?.get(c"tokenUsageFile")?, data],
    ) {
        failure(p, "token_usage_write_failed", e)?;
        return flag(p, false);
    }
    // The durable cumulative commit precedes the best-effort daily index.
    daily(p, a)?;
    flag(p, true)
}
fn get_usage(p: L<'_>) -> Result<L<'_>> {
    ledger(p, read(p, c"tokenUsageFile")?)
}
fn seed(p: L<'_>) -> Result<L<'_>> {
    let data = record(read(p, c"tokenUsageFile")?)?;
    let repo = deps(p)?.get(c"chatHistoryRepository")?;
    let ids = match call(repo, c"listSessionIds", &[]) {
        Ok(v) => v,
        Err(e) => {
            failure(p, "token_usage_seed_list_failed", e)?;
            return fields(
                p,
                &[("seeded", num(p, 0.0)?), ("persisted", flag(p, false)?)],
            );
        }
    };
    let mut seeded = 0.0;
    ids.for_each(|id| {
        if id.is_string("__aux__")? || id.is_string("__gateway__")? || data.get_key(id)?.truthy()? {
            return Ok(());
        }
        p.catch(|| {
            let history = call(repo, c"readStrict", &[id])?;
            let cli = persisted(p, id)?.optional(c"cli")?;
            let messages = call(
                root(p)?.get(c"codexUsage")?,
                c"projectHistoryUsage",
                &[
                    history,
                    fields(
                        p,
                        &[(
                            "perTurn",
                            flag(p, cli.is_string("codex-exp")? || cli.is_string("agy")?)?,
                        )],
                    )?,
                ],
            )?;
            let (mut input, mut output, mut turns) = (0.0, 0.0, 0.0);
            messages.for_each(|message| {
                let usage = if message.truthy()? {
                    message.get(c"usage")?
                } else {
                    message
                };
                if !usage.truthy()? {
                    return Ok(());
                }
                let has_input = n(p, usage.get(c"input_tokens")?)? != 0.0
                    || usage.get(c"input_tokens")?.is_number(0.0)?
                    || usage.get(c"input_tokens")?.is_string("0")?;
                let has_output = n(p, usage.get(c"output_tokens")?)? != 0.0
                    || usage.get(c"output_tokens")?.is_number(0.0)?
                    || usage.get(c"output_tokens")?.is_string("0")?;
                if !has_input && !has_output {
                    return Ok(());
                }
                input += n(p, usage.get(c"input_tokens")?)?;
                output += n(p, usage.get(c"output_tokens")?)?;
                turns += 1.0;
                Ok(())
            })?;
            if turns > 0.0 {
                data.set_key(
                    id,
                    fields(
                        p,
                        &[
                            ("inputTokens", num(p, input)?),
                            ("outputTokens", num(p, output)?),
                            ("turnCount", num(p, turns)?),
                        ],
                    )?,
                )?;
                seeded += 1.0;
            }
            Ok(())
        })?;
        Ok(())
    })?;
    let mut success = true;
    if seeded > 0.0 {
        let result = (|| {
            dep(
                p,
                c"atomicWriteJson",
                &[deps(p)?.get(c"tokenUsageFile")?, data],
            )?;
            emit_log(
                p,
                c"info",
                "token_usage_history_seeded",
                fields(p, &[("sessions", num(p, seeded)?)])?,
            )
        })();
        if let Err(e) = result {
            failure(p, "token_usage_seed_write_failed", e)?;
            success = false;
        }
    }
    fields(
        p,
        &[
            ("seeded", num(p, seeded)?),
            ("persisted", flag(p, success)?),
        ],
    )
}

fn windows<'a>(p: L<'a>, id: L<'a>, explicit: L<'a>) -> Result<L<'a>> {
    let stored = persisted(p, id)?;
    let provider = if explicit.truthy()? {
        explicit
    } else {
        or(
            if stored.truthy()? {
                stored.get(c"provider")?
            } else {
                stored
            },
            null(p)?,
        )?
    };
    if !provider.truthy()? {
        return fields(p, &[("providerId", null(p)?), ("windows", null(p)?)]);
    }
    let all = or(dep(p, c"readProviderWindows", &[])?, obj(p)?)?;
    let out = obj(p)?;
    for k in [c"today", c"week", c"month", c"all"] {
        let group = all.get(k)?;
        let value = if group.truthy()? {
            group.get_key(provider)?
        } else {
            group
        };
        out.set(
            k,
            if value.truthy()? {
                window(p, group.get_key(provider)?)?
            } else {
                null(p)?
            },
        )?;
    }
    if !out.get(c"all")?.truthy()? {
        let data = get_usage(p)?;
        let mut sums = [0.0; 6];
        values(data)?.for_each(|entry| {
            let by = entry.optional(c"byProvider")?;
            let exact = if by.truthy()? {
                by.get_key(provider)?
            } else {
                by
            };
            if !exact.truthy()? {
                return Ok(());
            }
            let b = aggregate(p, exact)?;
            for (i, k) in [
                c"inputTokens",
                c"freshInputTokens",
                c"cacheReadTokens",
                c"cacheWriteTokens",
                c"outputTokens",
                c"turnCount",
            ]
            .iter()
            .enumerate()
            {
                sums[i] += b.get(k)?.number()?;
            }
            Ok(())
        })?;
        if sums[0] + sums[4] > 0.0 {
            let unknown = (sums[0] - sums[1] - sums[2] - sums[3]).max(0.0);
            out.set(
                c"all",
                fields(
                    p,
                    &[
                        ("inputTokens", num(p, sums[0])?),
                        ("consumedInputTokens", num(p, sums[0])?),
                        ("freshInputTokens", num(p, sums[1])?),
                        ("cacheReadTokens", num(p, sums[2])?),
                        ("cacheWriteTokens", num(p, sums[3])?),
                        ("unattributedInputTokens", num(p, unknown)?),
                        ("breakdownKnown", flag(p, unknown == 0.0)?),
                        ("outputTokens", num(p, sums[4])?),
                        ("turnCount", num(p, sums[5])?),
                    ],
                )?,
            )?;
        } else {
            let current = data.get_key(id)?;
            out.set(
                c"attributionUnknown",
                flag(
                    p,
                    current.truthy()?
                        && n(p, current.get(c"inputTokens")?)?
                            + n(p, current.get(c"outputTokens")?)?
                            > 0.0,
                )?,
            )?;
        }
    }
    fields(p, &[("providerId", provider), ("windows", out)])
}
fn broadcast_provider<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let attribution = with_default(a[1], obj(p)?)?;
    let result = windows(p, a[0], or(attribution.get(c"providerId")?, null(p)?)?)?;
    let route = obj(p)?;
    if attribution.get(c"routeAttemptId")?.truthy()? {
        route.set(c"providerRouteScope", text(p, "attempt")?)?;
        for k in [
            c"runtimeEpoch",
            c"turnId",
            c"decisionId",
            c"routeAttemptId",
            c"routeGeneration",
            c"attemptNo",
            c"providerId",
            c"providerRevision",
        ] {
            route.set(k, attribution.get(k)?)?;
        }
    }
    let payload = fields(
        p,
        &[
            ("type", text(p, "provider_token_stats")?),
            ("windows", result.get(c"windows")?),
        ],
    )?;
    payload.spread_from(route)?;
    dep(p, c"broadcast", &[a[0], payload])?;
    result.get(c"windows")
}
fn tracker<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(deps(p)?.get(c"roleTokenTracker")?, k, a)
}
fn broadcast_role<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let role = tracker(p, c"snapshot", &[id])?;
    if !role.truthy()? {
        return null(p);
    }
    dep(
        p,
        c"broadcast",
        &[
            id,
            fields(p, &[("type", text(p, "role_token_stats")?), ("role", role)])?,
        ],
    )?;
    Ok(role)
}
fn record_role<'a>(p: L<'a>, k: &CStr, info: L<'a>) -> Result<L<'a>> {
    if !tracker(p, k, &[info])?.truthy()? {
        return flag(p, false);
    }
    broadcast_role(p, info.get(c"sessionId")?)?;
    flag(p, true)
}
fn reconcile<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let attribution = with_default(a[2], obj(p)?)?;
    let stored = persisted(p, a[0])?;
    if !stored.truthy()? {
        return flag(p, false);
    }
    let cli = stored.get(c"cli")?;
    if !(cli.is_string("codex")? || cli.is_string("codex-exp")?) || !a[1].truthy()? {
        return flag(p, false);
    }
    let usage = a[1];
    let read = n(
        p,
        if usage.get(c"cache_read_input_tokens")?.nullish()? {
            usage.get(c"cached_input_tokens")?
        } else {
            usage.get(c"cache_read_input_tokens")?
        },
    )?;
    let input = n(p, usage.get(c"input_tokens")?)?;
    let input = if usage.get(c"cache_read_input_tokens")?.nullish()? {
        (input - read).max(0.0)
    } else {
        input
    };
    let output = n(p, usage.get(c"output_tokens")?)?;
    let write = n(p, usage.get(c"cache_creation_input_tokens")?)?;
    let snapshot = or(tracker(p, c"snapshot", &[a[0]])?, obj(p)?)?;
    // Root cumulative usage is independent of subagent rollout counters.
    let main = or(snapshot.get(c"main")?, obj(p)?)?;
    let missing = obj(p)?;
    let mut total = 0.0;
    for (k, v) in [
        (c"inputTokens", input),
        (c"outputTokens", output),
        (c"cacheWrite", write),
        (c"cacheRead", read),
    ] {
        let v = (v - n(p, main.get(k)?)?).max(0.0);
        total += v;
        missing.set(k, num(p, v)?)?;
    }
    if total == 0.0 {
        return flag(p, false);
    }
    let explicit = attribution.get(c"providerId")?;
    let provider = if explicit.truthy()? {
        explicit
    } else {
        or(stored.get(c"provider")?, text(p, "_default_")?)?
    };
    let default = provider.is_string("_default_")?;
    let summary = if default {
        null(p)?
    } else {
        p.catch(|| dep(p, c"getProviderSummary", &[text(p, "codex")?, provider]))?
            .unwrap_or(null(p)?)
    };
    let mut name = attribution.get(c"providerName")?;
    if !name.truthy()? {
        name = if summary.truthy()? {
            summary.get(c"name")?
        } else {
            summary
        };
    }
    if !name.truthy()? {
        name = if default {
            text(p, "Default login")?
        } else {
            provider
        };
    }
    let mut model = attribution.get(c"model")?;
    if !model.truthy()? {
        model = or(
            dep(p, c"getEffectiveSessionModel", &[stored])?,
            text(p, "")?,
        )?;
    }
    record_role(
        p,
        c"accumulate",
        fields(
            p,
            &[
                ("sessionId", a[0]),
                ("role", text(p, "main")?),
                ("providerId", provider),
                ("providerName", name),
                ("model", model),
                ("usage", missing),
            ],
        )?,
    )
}
fn require_fn(value: L<'_>, name: &str) -> Result<()> {
    if !callable(value)? {
        return Err(value.type_error(&format!("token usage dependency missing: {name}")));
    }
    Ok(())
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if !d.truthy()? || !object(d)? {
        return Err(d.type_error("token usage dependencies are required"));
    }
    let fs = d.get(c"fs")?;
    if !fs.truthy()? || !callable(fs.get(c"readFileSync")?)? {
        return Err(d.type_error("token usage dependency missing: fs.readFileSync"));
    }
    for k in [
        c"atomicWriteJson",
        c"readProviderWindows",
        c"getProviderSummary",
        c"getEffectiveSessionModel",
        c"broadcast",
    ] {
        require_fn(d.get(k)?, k.to_str().unwrap())?;
    }
    let sessions = d.get(c"persistedSessions")?;
    if !sessions.truthy()? || !callable(sessions.get(c"get")?)? {
        return Err(d.type_error("token usage dependency missing: persistedSessions"));
    }
    let repo = d.get(c"chatHistoryRepository")?;
    if !repo.truthy()?
        || !callable(repo.get(c"listSessionIds")?)?
        || !callable(repo.get(c"readStrict")?)?
    {
        return Err(d.type_error("token usage dependency missing: chatHistoryRepository"));
    }
    for k in [
        c"accumulate",
        c"accumulateObserved",
        c"snapshot",
        c"reset",
        c"readLedger",
    ] {
        let tracker = d.get(c"roleTokenTracker")?;
        if !tracker.truthy()? || !callable(tracker.get(k)?)? {
            return Err(d.type_error(&format!(
                "token usage dependency missing: roleTokenTracker.{}",
                k.to_str().unwrap()
            )));
        }
    }
    for k in [c"tokenUsageFile", c"tokenDailyFile"] {
        let file = d.get(k)?;
        if file.kind()? != sys::ValueType::napi_string || !file.truthy()? {
            return Err(d.type_error(&format!(
                "token usage dependency missing: {}",
                k.to_str().unwrap()
            )));
        }
    }
    let now = if callable(d.get(c"now")?)? {
        d.get(c"now")?
    } else {
        function(d, "now", 0, 0, |p, _| {
            p.global()?.get(c"Date")?.construct(&[])
        })?
    };
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("deps", d),
            ("fs", d.get(c"fs")?),
            (
                "logger",
                or(d.get(c"logger")?, d.global()?.get(c"console")?)?,
            ),
            ("now", now),
        ],
    )?;
    defaulted_methods(
        p,
        &[
            ("consumedInput", 1, 1, |p, a| {
                parts(p, a[0])?.get(c"consumedInputTokens")
            }),
            ("accumulateTokenUsage", 2, 3, accumulate),
            ("accumulateTokenDaily", 2, 3, daily),
            ("getTokenUsage", 0, 0, |p, _| get_usage(p)),
            ("seedTokenUsageFromHistory", 0, 0, |p, _| seed(p)),
            ("providerTokenWindows", 1, 2, |p, a| {
                windows(p, a[0], with_default(a[1], null(p)?)?)
            }),
            ("broadcastProviderTokenStats", 1, 2, broadcast_provider),
            ("broadcastRoleTokenStats", 1, 1, |p, a| {
                broadcast_role(p, a[0])
            }),
            ("recordRoleTokenUsage", 1, 1, |p, a| {
                record_role(p, c"accumulate", a[0])
            }),
            ("recordUsageObserved", 1, 1, |p, a| {
                record_role(p, c"accumulateObserved", a[0])
            }),
            ("reconcileCodexRoleUsage", 2, 3, reconcile),
            ("resetRoleTokenUsage", 1, 1, |p, a| {
                tracker(p, c"reset", &[a[0]])?;
                undef(p)
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn token_usage_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let p = fields(ports, &[("ports", ports)])?;
    let api = defaulted_methods(
        p,
        &[
            ("createTokenUsageRoutes", 1, 1, |p, a| create(root(p)?, a)),
            ("aggregateBucket", 1, 1, |p, a| aggregate(p, a[0])),
            ("consumedInput", 1, 1, |p, a| {
                parts(p, a[0])?.get(c"consumedInputTokens")
            }),
            ("eventTokenCount", 1, 1, |p, a| count(p, a[0])),
            ("localDateKey", 1, 1, |_, a| local_date(a[0])),
            ("normalizeUsageLedger", 1, 1, |p, a| ledger(p, a[0])),
            ("normalizeWindowBucket", 1, 1, |p, a| window(p, a[0])),
            ("tokenCount", 1, 2, |p, a| {
                let value = call(native(p)?, c"normalizedUsageTokenCount", &[a[0]])?;
                if value.nullish()? {
                    return num(p, 0.0);
                }
                let max = with_default(a[1], num(p, MAX)?)?;
                // Relational comparison accepts BigInt limits; Number conversion is
                // exact for all safe integer counts and preserves lazy coercion.
                let primitive = if object(max)? || callable(max)? {
                    max.number_hint_primitive()?
                } else {
                    max
                };
                let limit = if primitive.kind()? == sys::ValueType::napi_bigint {
                    primitive.explicit_number()?
                } else {
                    primitive.number()?
                };
                if value.number()? > limit {
                    num(p, 0.0)
                } else {
                    Ok(value)
                }
            }),
            ("usageComponents", 1, 1, |p, a| parts(p, a[0])),
        ],
    )?;
    api.set(c"MAX_EVENT_TOKENS", num(p, MAX)?)?;
    api.set(c"LARGE_EVENT_TOKEN_THRESHOLD", num(p, 100_000_000.0)?)?;
    api.set(
        c"PUBLIC_USAGE_ERROR",
        text(p, "Token usage is temporarily unavailable")?,
    )?;
    api.set(
        c"EMPTY_ROLE_SNAPSHOT",
        fields(
            p,
            &[
                ("main", null(p)?),
                ("sub", null(p)?),
                ("subByProvider", array(p)?.freeze()?),
            ],
        )?
        .freeze()?,
    )?;
    Ok(api.raw())
}
