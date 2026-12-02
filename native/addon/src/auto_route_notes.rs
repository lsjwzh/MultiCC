//! Persist the display-only routing note and remember the last successful line.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn clean(v: L<'_>, max: f64) -> Result<L<'_>> {
    if v.kind()? != sys::ValueType::napi_string {
        return null(v);
    }
    let trimmed = call(v, c"trim", &[])?;
    if trimmed.truthy()? {
        slice(trimmed, 0., Some(max))
    } else {
        null(v)
    }
}
fn clean_field<'a>(e: L<'a>, k: &CStr, max: f64) -> Result<L<'a>> {
    clean(e.get(k)?, max)
}
fn wants(e: L<'_>) -> Result<bool> {
    Ok(e.get(c"routePhase")?.is_string("selected")?
        && e.get(c"routing")?.truthy()?
        && !e
            .get(c"routing")?
            .get(c"code")?
            .is_string("jev_not_prepared")?
        && clean_field(e, c"providerName", 256.)?.truthy()?)
}
fn route(e: L<'_>) -> Result<L<'_>> {
    let r = e.get(c"routing")?;
    let metadata = if r.truthy()? && object(r)? {
        let tier = |k: &CStr| -> Result<L<'_>> {
            let v = r.get(k)?;
            if integer(v)? {
                Ok(v)
            } else {
                null(r)
            }
        };
        let latency = r.get(c"latencyMs")?.explicit_number()?;
        fields(
            e,
            &[
                ("source", clean_field(r, c"source", 32.)?),
                ("code", clean_field(r, c"code", 64.)?),
                ("tierIndex", tier(c"tierIndex")?),
                ("tierCount", tier(c"tierCount")?),
                (
                    "latencyMs",
                    if latency.is_finite() {
                        num(e, latency)?
                    } else {
                        null(e)?
                    },
                ),
                ("onUnknown", clean_field(r, c"onUnknown", 32.)?),
            ],
        )?
    } else {
        null(e)?
    };
    fields(
        e,
        &[
            ("routePhase", text(e, "selected")?),
            ("protocol", clean_field(e, c"protocol", 64.)?),
            ("providerId", clean_field(e, c"providerId", 256.)?),
            ("providerName", clean_field(e, c"providerName", 256.)?),
            ("model", clean_field(e, c"model", 256.)?),
            ("tier", clean_field(e, c"tier", 64.)?),
            ("preferredTier", clean_field(e, c"preferredTier", 64.)?),
            ("routing", metadata),
        ],
    )
}
fn remember<'a>(f: L<'a>, id: L<'a>, e: L<'a>, success: bool) -> Result<()> {
    let records = f.get(c"records")?;
    let get = records.optional(c"get")?;
    if get.nullish()? {
        return Ok(());
    }
    let rec = get.call(records, &[id])?;
    if !rec.truthy()? {
        return Ok(());
    }
    let key = || {
        f.get(c"selectionKey")?
            .call_plain(&[rec.get(c"providerSelection")?])
    };
    if success {
        let last = rec.get(c"autoProviderLastRoute")?;
        if !last.truthy()?
            || !last
                .get(c"providerId")?
                .equals(clean_field(e, c"providerId", 256.)?)?
            || !last.get(c"selectionKey")?.equals(key()?)?
        {
            return Ok(());
        }
        last.set(c"succeededAt", num(f, now(f)?.explicit_number()?)?)?;
    } else {
        let provider = clean_field(e, c"providerId", 256.)?;
        if !provider.truthy()? {
            return Ok(());
        }
        let value = fields(
            f,
            &[
                ("selectionKey", key()?),
                (
                    "cli",
                    clean(
                        or(e.get(c"cli")?, or(rec.get(c"cli")?, text(f, "claude")?)?)?,
                        64.,
                    )?,
                ),
                ("providerId", provider),
                ("providerName", clean_field(e, c"providerName", 256.)?),
                ("model", clean_field(e, c"model", 256.)?),
                ("tier", clean_field(e, c"tier", 64.)?),
                ("at", num(f, now(f)?.explicit_number()?)?),
            ],
        )?;
        rec.set(c"autoProviderLastRoute", value)?;
    }
    f.catch(|| {
        f.get(c"save")?
            .call_plain(&[text(f, "runtime.auto-provider-route")?])
    })?;
    Ok(())
}
fn warn<'a>(st: L<'a>, error: L<'a>) -> Result<L<'a>> {
    st.catch(|| {
        let logger = st.get(c"logger")?;
        let warn = logger.optional(c"warn")?;
        if warn.nullish()? {
            return undef(st);
        }
        let msg = error.optional(c"message")?;
        warn.call(
            logger,
            &[
                text(st, "chat_auto_route_note_failed")?,
                fields(
                    st,
                    &[
                        ("sessionId", st.get(c"sessionId")?),
                        ("message", if msg.truthy()? { msg } else { string(error)? }),
                    ],
                )?,
            ],
        )
    })?;
    undef(st)
}
fn persist<'a>(f: L<'a>, id: L<'a>, e: L<'a>) -> Result<L<'a>> {
    let append = f.get(c"append")?;
    if !callable(append)? || !wants(e)? {
        return null(f);
    }
    let route = route(e)?;
    let mut turn = clean_field(e, c"turnId", 128.)?;
    if !turn.truthy()? {
        let ts = e.get(c"ts")?;
        turn = string(if ts.truthy()? { ts } else { date_now(e)? })?
    }
    let attempt = or(
        num(e, e.get(c"attemptNo")?.explicit_number()?)?,
        num(e, 1.)?,
    )?;
    let message_id = cat(
        e,
        &[
            text(e, "auto-route-")?,
            turn,
            text(e, "-")?,
            string(attempt)?,
        ],
    )?;
    let st = fields(f, &[("sessionId", id), ("logger", f.get(c"logger")?)])?;
    let persist = || {
        let model = route.get(c"model")?;
        let mut content = cat(e, &[text(e, "Auto → ")?, route.get(c"providerName")?])?;
        if model.truthy()? {
            content = cat(e, &[content, text(e, " · ")?, model])?
        }
        let saved = append.call_plain(&[
            id,
            fields(
                f,
                &[
                    ("role", text(f, "system")?),
                    ("kind", text(f, "auto_route")?),
                    ("content", content),
                    ("ts", num(f, now(f)?.explicit_number()?)?),
                    ("clientMsgId", message_id),
                    ("autoRoute", route),
                ],
            )?,
        ])?;
        let then = saved.optional(c"then")?;
        if callable(then)? {
            let ok = function(st, "onSaved", 1, 1, |st, a| {
                if a[0].equals(flag(st, false)?)? {
                    warn(st, text(st, "append rejected")?)?;
                }
                undef(st)
            })?;
            let failed = function(st, "onFailure", 1, 1, |st, a| warn(st, a[0]))?;
            then.call(saved, &[ok, failed])?;
        } else if saved.equals(flag(f, false)?)? {
            warn(st, text(st, "append rejected")?)?;
            return null(f);
        }
        Ok(message_id)
    };
    match persist() {
        Ok(v) => Ok(v),
        Err(err) => {
            warn(st, caught_value(st, err)?)?;
            null(f)
        }
    }
}
fn lookup(records: L<'_>) -> Result<L<'_>> {
    // Keep even undefined or null record collections inside a traced JS object.
    let st = fields(records, &[("records", records)])?;
    function(st, "lastGoodRoute", 1, 2, |st, a| {
        let records = st.get(c"records")?;
        let mut best = null(st)?;
        if !a[0].truthy()? || !callable(records.optional(c"entries")?)? {
            return Ok(best);
        }
        let excluded = with_default(a[1], null(st)?)?;
        call(records, c"entries", &[])?.for_each(|pair| {
            if pair.element(0)?.equals(excluded)? {
                return Ok(());
            }
            let r = pair.element(1)?.optional(c"autoProviderLastRoute")?;
            if !r.truthy()?
                || !r.get(c"selectionKey")?.equals(a[0])?
                || !r.get(c"providerId")?.truthy()?
            {
                return Ok(());
            }
            let at = r.get(c"succeededAt")?.explicit_number()?;
            if at.is_finite() && (!best.truthy()? || at > best.get(c"succeededAt")?.number()?) {
                best = fields(
                    st,
                    &[
                        ("cli", or(r.get(c"cli")?, null(st)?)?),
                        ("providerId", r.get(c"providerId")?),
                        ("model", or(r.get(c"model")?, null(st)?)?),
                        ("succeededAt", num(st, at)?),
                    ],
                )?;
            }
            Ok(())
        })?;
        Ok(best)
    })
}
fn create<'a>(p: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let o = default_object(o)?;
    if !callable(o.get(c"broadcast")?)? {
        return Err(p.type_error("[auto-route-notes] broadcast is required"));
    }
    let f = pick(o, &[c"records", c"append", c"save", c"broadcast"])?;
    f.set(c"selectionKey", p.get(c"selectionKey")?)?;
    f.set(
        c"logger",
        with_default(o.get(c"logger")?, p.global()?.get(c"console")?)?,
    )?;
    f.set(
        c"now",
        with_default(o.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
    )?;
    let emit = function(f, "emit", 2, 2, |f, a| {
        let mut event = a[1];
        if event.truthy()? && event.get(c"type")?.is_string("provider_auto_route")? {
            let phase = event.get(c"routePhase")?;
            if phase.is_string("succeeded")? {
                remember(f, a[0], event, true)?
            } else if phase.is_string("selected")? || phase.is_string("switched")? {
                remember(f, a[0], event, false)?;
                let id = persist(f, a[0], event)?;
                if id.truthy()? {
                    event = copy(event, &[("noteClientMsgId", id)])?
                }
            }
        }
        f.get(c"broadcast")?.call_plain(&[a[0], event])
    })?;
    emit.set(c"lastGoodRoute", lookup(f.get(c"records")?)?)?;
    Ok(emit)
}
#[napi]
pub fn auto_route_notes(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(
        p,
        &[
            ("createAutoRouteNotes", 0, 1, |p, a| create(p, a[0])),
            ("createLastGoodRouteLookup", 1, 1, |_, a| lookup(a[0])),
            ("noteRoute", 1, 1, |_, a| route(a[0])),
            ("wantsNote", 1, 1, |p, a| flag(p, wants(a[0])?)),
        ],
    )?;
    api.set(c"NOTE_KIND", text(p, "auto_route")?)?;
    Ok(api.raw())
}
