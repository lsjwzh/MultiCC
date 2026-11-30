//! Migrate persisted supervisor state in place before rearming active sessions.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn positive(v: L<'_>) -> Result<Option<f64>> {
    let n = v.explicit_number()?;
    Ok((n.is_finite() && n > 0.).then_some(n))
}
fn assign<'a>(s: L<'a>, key: &CStr, v: L<'a>, changed: &mut bool) -> Result<()> {
    s.set(key, v)?;
    *changed = true;
    Ok(())
}
fn migrate<'a>(s: L<'a>, kernel: L<'a>, at: f64, changed: &mut bool) -> Result<()> {
    if !object(s)? {
        return Ok(());
    }
    let no = null(s)?;
    if !s.get(c"evaluating")?.is_false()? {
        assign(s, c"evaluating", flag(s, false)?, changed)?;
    }
    if s.get(c"pausedBy")?.undefined()? {
        assign(s, c"pausedBy", no, changed)?;
    }
    let stall = s.get(c"stall")?;
    if object(stall)? && stall.get(c"consecutiveFaults")?.undefined()? {
        assign(stall, c"consecutiveFaults", num(s, 0.)?, changed)?;
    }
    for k in [c"retryAt", c"retryCategory"] {
        if s.get(k)?.undefined()? {
            assign(s, k, no, changed)?;
        }
    }
    let active = s.get(c"status")?.is_string("active")?;
    if active {
        let retry = s.get(c"retryAt")?;
        if let Some(n) = positive(retry)? {
            s.set(c"retryAt", num(s, n)?)?;
            let cat = s.get(c"retryCategory")?;
            if !cat.is_string("capacity")? && !cat.is_string("fault")? {
                assign(s, c"retryCategory", text(s, "fault")?, changed)?;
            }
        } else {
            if !retry.nullish()? {
                assign(s, c"retryAt", no, changed)?;
            }
            if !s.get(c"retryCategory")?.nullish()? {
                assign(s, c"retryCategory", no, changed)?;
            }
        }
    } else if !s.get(c"retryAt")?.nullish()? || !s.get(c"retryCategory")?.nullish()? {
        s.set(c"retryAt", no)?;
        assign(s, c"retryCategory", no, changed)?;
    }
    let reflect = s.global()?.get(c"Reflect")?;
    if call(reflect, c"has", &[s, text(s, "maxRounds")?])?.truthy()? {
        s.delete(c"maxRounds")?;
        *changed = true;
    }
    let duration = s.get(c"maxDurationMinutes")?;
    let clamped = call(
        kernel,
        c"clampDuration",
        &[fields(s, &[("maxDurationMinutes", duration)])?],
    )?;
    let n = clamped.optional(c"maxDurationMinutes")?.explicit_number()?;
    let minutes = if n == 0. || n.is_nan() { 120. } else { n };
    if duration.number_value()? != Some(minutes) {
        assign(s, c"maxDurationMinutes", num(s, minutes)?, changed)?;
    }
    if active {
        if positive(s.get(c"deadlineAt")?)?.is_none() {
            s.set(c"maxDurationMinutes", num(s, 120.)?)?;
            s.set(c"startedAt", num(s, at)?)?;
            assign(s, c"deadlineAt", num(s, at + 7200000.)?, changed)?;
        } else if positive(s.get(c"startedAt")?)?.is_none() {
            assign(
                s,
                c"startedAt",
                num(s, positive(s.get(c"updatedAt")?)?.unwrap_or(at))?,
                changed,
            )?;
        }
    } else {
        let started = s.get(c"startedAt")?;
        let start = match positive(started)? {
            Some(t) => t,
            None => positive(s.get(c"updatedAt")?)?.unwrap_or(at),
        };
        if started.number_value()? != Some(start) {
            assign(s, c"startedAt", num(s, start)?, changed)?;
        }
        if positive(s.get(c"deadlineAt")?)?.is_none() {
            assign(s, c"deadlineAt", num(s, start + minutes * 60000.)?, changed)?;
        }
    }
    Ok(())
}
fn get_record<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"records")?, c"get", &[id])
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = a[0];
    let records = deps.get(c"persistedSessions")?;
    let s = fields(
        p,
        &[("records", records), ("save", deps.get(c"saveSessions")?)],
    )?;
    let mut changed = false;
    let res = (|| -> Result<()> {
        let at = call(p.global()?.get(c"Date")?, c"now", &[])?.number()?;
        call(records, c"values", &[])?.for_each(|record| {
            if record.truthy()? {
                let state = record.get(c"unattended")?;
                if object(state)? {
                    migrate(state, p.get(c"kernel")?, at, &mut changed)?;
                }
            }
            Ok(())
        })
    })();
    if let Err(err) = res {
        let message = if let Some(e) = p.exception_value()? {
            let v = e.optional(c"message")?;
            if v.truthy()? {
                v
            } else {
                e
            }
        } else {
            text(p, &err.reason)?
        };
        let logger = deps.get(c"logger")?;
        let log = logger.get(c"log")?;
        if !log.nullish()? {
            log.call(
                logger,
                &[call(
                    text(p, "[unattended] boot migration failed: ")?,
                    c"concat",
                    &[message],
                )?],
            )?;
        }
    }
    if changed {
        p.catch(|| s.get(c"save")?.call_plain(&[text(p, "unattended.boot")?]))?;
    }
    let callbacks = methods(
        s,
        &[
            ("getRecord", 1, |s, a| get_record(s, a[0])),
            ("persistState", 2, |s, a| {
                let r = get_record(s, a[0])?;
                if !r.truthy()? {
                    return null(s);
                }
                if a[1].nullish()? {
                    r.delete(c"unattended")?;
                } else {
                    r.set(c"unattended", a[1])?;
                }
                s.get(c"save")?
                    .call_plain(&[text(s, "unattended.state")?])?;
                fallback(r.get(c"unattended")?, V::Null)
            }),
        ],
    )?;
    let host = p.get(c"connect")?.call_plain(&[deps, callbacks])?;
    call(records, c"entries", &[])?.for_each(|entry| {
        if entry
            .element(1)?
            .optional(c"unattended")?
            .optional(c"status")?
            .is_string("active")?
        {
            call(host, c"rearmTimer", &[entry.element(0)?])?;
        }
        Ok(())
    })?;
    Ok(host)
}
#[napi]
pub fn unattended_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[("createUnattendedRuntime", 1, create)],
    )?
    .raw())
}
