//! In-memory compatibility waits. Durable delivery and API retry policy have separate owners.
mod poll;
mod progress;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn clock(s: L<'_>) -> Result<L<'_>> {
    call(s.global()?.get(c"Date")?, c"now", &[])
}
fn moment<'a>(s: L<'a>, v: L<'a>) -> Result<L<'a>> {
    if v.truthy()? {
        Ok(v)
    } else {
        clock(s)
    }
}
fn number(v: L<'_>) -> Result<f64> {
    Ok(v.global()?
        .get(c"Number")?
        .call_plain(&[v])?
        .number_value()?
        .unwrap_or(f64::NAN))
}
fn after<'a>(s: L<'a>, now: L<'a>, sec: L<'a>) -> Result<L<'a>> {
    let delta = num(s, number(sec)? * 1000.)?;
    s.get(c"add")?.call_plain(&[now, delta])
}
fn log(s: L<'_>, msg: &str) -> Result<()> {
    s.get(c"log")?
        .call_plain(&[text(s, &format!("[wait] {msg}"))?])?;
    Ok(())
}
fn global<'a>(s: L<'a>, k: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(s.global()?, k, args)
}
fn unref(t: L<'_>) -> Result<()> {
    if t.truthy()? && t.get(c"unref")?.truthy()? {
        call(t, c"unref", &[])?;
    }
    Ok(())
}
fn lookup<'a>(s: L<'a>, map: &CStr, key: L<'a>) -> Result<L<'a>> {
    call(s.get(map)?, c"get", &[key])
}
fn drop_key<'a>(s: L<'a>, map: &CStr, key: L<'a>) -> Result<L<'a>> {
    call(s.get(map)?, c"delete", &[key])
}
fn set_key<'a>(s: L<'a>, map: &CStr, k: L<'a>, v: L<'a>) -> Result<()> {
    call(s.get(map)?, c"set", &[k, v])?;
    Ok(())
}
fn ok(s: L<'_>, v: bool) -> Result<L<'_>> {
    fields(s, &[("ok", flag(s, v)?)])
}
fn init<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    for k in [c"inject", c"exec", c"isBusy", c"log", c"hasExplicitWait"] {
        let f = opts.get(k)?;
        if f.truthy()? {
            s.set(k, f)?;
        }
    }
    if !s.get(c"ticker")?.truthy()? {
        let cb = function(s, "tick", 0, 0, |s, _| {
            ignored(s, || async_result(s, || poll::tick(s, undef(s)?)))?;
            undef(s)
        })?;
        let t = global(s, c"setInterval", &[cb, num(s, 1000.)?])?;
        s.set(c"ticker", t)?;
        unref(t)?;
    }
    undef(s)
}
fn stop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let t = s.get(c"ticker")?;
    if t.truthy()? {
        global(s, c"clearInterval", &[t])?;
        s.set(c"ticker", null(s)?)?;
    }
    let pending = s.get(c"pending")?;
    pending.for_each(|t| {
        global(s, c"clearTimeout", &[t])?;
        Ok(())
    })?;
    call(pending, c"clear", &[])?;
    undef(s)
}
fn register<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let spec = a[0];
    let now = moment(s, a[1])?;
    let who = spec.optional(c"session")?;
    if !who.truthy()? {
        return Err(error_value(s, "session required")?.throw_error());
    }
    let mode = if spec.get(c"mode")?.is_string("callback")? {
        "callback"
    } else {
        "poll"
    };
    let id = call(
        text(s, "w_")?,
        c"concat",
        &[s.get(c"randomHex")?.call_plain(&[num(s, 6.)?])?],
    )?;
    let token = s.get(c"randomHex")?.call_plain(&[num(s, 16.)?])?;
    let cwd = spec.get(c"cwd")?;
    let prefix = spec.get(c"injectPrefix")?;
    let mode_val = text(s, mode)?;
    let w = fields(
        s,
        &[
            ("id", id),
            ("token", token),
            ("session", who),
            ("mode", mode_val),
            (
                "cwd",
                if cwd.truthy()? {
                    cwd
                } else {
                    call(s.get(c"process")?, c"cwd", &[])?
                },
            ),
            (
                "injectPrefix",
                if prefix.string()?.is_some() {
                    prefix
                } else {
                    null(s)?
                },
            ),
            ("createdAt", now),
            ("checks", num(s, 0.)?),
            ("inFlight", flag(s, false)?),
        ],
    )?;
    let numeric = |k: &CStr, min: f64, def: f64| -> Result<L<'a>> {
        let n = number(spec.get(k)?)?;
        num(
            s,
            if n == 0. || n.is_nan() {
                def
            } else {
                n.max(min)
            },
        )
    };
    if mode == "poll" {
        if !spec.get(c"pollCmd")?.truthy()? && !spec.get(c"pollUrl")?.truthy()? {
            return Err(error_value(s, "poll mode needs pollCmd or pollUrl")?.throw_error());
        }
        if !spec.get(c"untilContains")?.truthy()? && !spec.get(c"untilRegex")?.truthy()? {
            return Err(
                error_value(s, "poll mode needs untilContains or untilRegex")?.throw_error(),
            );
        }
        for k in [c"pollCmd", c"pollUrl", c"untilContains", c"untilRegex"] {
            w.set(k, fallback(spec.get(k)?, V::Null)?)?;
        }
        let interval = numeric(c"intervalSec", 3., 15.)?;
        w.set(c"intervalSec", interval)?;
        w.set(c"maxChecks", numeric(c"maxChecks", 1., 40.)?)?;
        w.set(c"nextAt", after(s, now, interval)?)?;
    } else {
        let t = numeric(c"timeoutSec", 10., 1800.)?;
        w.set(c"timeoutSec", t)?;
        w.set(c"expireAt", after(s, now, t)?)?;
    }
    set_key(s, c"waits", id, w)?;
    log(
        s,
        &format!(
            "registered {} mode={mode} session={}",
            fold_string(id)?,
            fold_string(who)?
        ),
    )?;
    fields(s, &[("id", id), ("token", token), ("mode", mode_val)])
}
fn resolve<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let w = lookup(s, c"waits", id)?;
    let issue = if !w.truthy()? {
        Some("wait not found")
    } else if !w.get(c"token")?.equals(a[1])? {
        Some("bad token")
    } else {
        None
    };
    if let Some(msg) = issue {
        return fields(s, &[("ok", flag(s, false)?), ("error", text(s, msg)?)]);
    }
    drop_key(s, c"waits", id)?;
    let prefix = fallback(w.get(c"injectPrefix")?, V::from("[等待的数据已返回]"))?;
    log(s, &format!("resolved {} via callback", fold_string(id)?))?;
    let data = if a[2].string()?.is_some() {
        a[2]
    } else {
        json_call(s, c"stringify", a[2])?
    };
    progress::deliver(
        s,
        w.get(c"session")?,
        call(string(prefix)?, c"concat", &[text(s, "\n")?, data])?,
        undef(s)?,
        false,
    )?;
    ok(s, true)
}
fn list_for<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let out = array(s)?;
    call(s.get(c"waits")?, c"values", &[])?.for_each(|w| {
        if w.get(c"session")?.equals(a[0])? {
            let view = pick(
                w,
                &[
                    c"id",
                    c"session",
                    c"mode",
                    c"checks",
                    c"maxChecks",
                    c"intervalSec",
                    c"pollCmd",
                    c"pollUrl",
                    c"untilContains",
                    c"untilRegex",
                    c"createdAt",
                ],
            )?;
            view.set(c"checks", fallback(view.get(c"checks")?, V::Number(0.))?)?;
            call(out, c"push", &[view])?;
        }
        Ok(())
    })?;
    Ok(out)
}
fn has<'a>(s: L<'a>, session: L<'a>) -> Result<bool> {
    let mut found = false;
    call(s.get(c"waits")?, c"values", &[])?.for_each_while(|w| {
        found = w.get(c"session")?.equals(session)?;
        Ok(!found)
    })?;
    Ok(found
        || s.catch(|| s.get(c"hasExplicitWait")?.call_plain(&[session])?.truthy())?
            .unwrap_or(false))
}
fn cancel_for<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mut count = 0.;
    s.get(c"waits")?.for_each(|entry| {
        if entry.get_key(num(s, 1.)?)?.get(c"session")?.equals(a[0])? {
            drop_key(s, c"waits", entry.get_key(num(s, 0.)?)?)?;
            count += 1.;
        }
        Ok(())
    })?;
    for k in [c"auto", c"background", c"interrupt", c"result"] {
        drop_key(s, k, a[0])?;
    }
    num(s, count)
}
fn stats<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let size = |key: &CStr| s.get(key)?.get(c"size");
    fields(
        s,
        &[
            ("waits", size(c"waits")?),
            ("autoSessions", size(c"auto")?),
            ("bgSessions", size(c"background")?),
            ("interruptSessions", size(c"interrupt")?),
            ("tickerRunning", flag(s, s.get(c"ticker")?.truthy()?)?),
            ("pendingTimers", size(c"pending")?),
        ],
    )
}
#[napi]
pub fn wait_injector_owner(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let s = L::new(&env, ports);
    let map = s.global()?.get(c"Map")?;
    for k in [c"waits", c"auto", c"background", c"interrupt", c"result"] {
        s.set(k, map.construct(&[])?)?;
    }
    s.set(c"pending", s.global()?.get(c"Set")?.construct(&[])?)?;
    s.set(c"ticker", null(s)?)?;
    let noop = function(s, "noop", 0, 0, |s, _| undef(s))?;
    s.set(c"log", noop)?;
    s.set(
        c"inject",
        function(s, "inject", 0, 0, |s, _| resolved(undef(s)?))?,
    )?;
    s.set(
        c"exec",
        function(s, "exec", 0, 0, |s, _| {
            resolved(fields(
                s,
                &[("stdout", text(s, "")?), ("code", num(s, 1.)?)],
            )?)
        })?,
    )?;
    s.set(
        c"hasExplicitWait",
        function(s, "hasExplicitWait", 0, 0, |s, _| flag(s, false))?,
    )?;
    let api = defaulted_methods(
        s,
        &[
            ("init", 0, 1, init),
            ("stop", 0, 0, stop),
            ("register", 2, 2, register),
            ("resolve", 3, 3, resolve),
            ("cancel", 1, 1, |s, a| {
                ok(s, drop_key(s, c"waits", a[0])?.truthy()?)
            }),
            ("cancelForSession", 1, 1, cancel_for),
            ("listForSession", 1, 1, list_for),
            ("hasWait", 1, 1, |s, a| flag(s, has(s, a[0])?)),
            ("tick", 1, 1, |s, a| async_result(s, || poll::tick(s, a[0]))),
            ("stats", 0, 0, stats),
            ("autoContinue", 1, 2, |s, a| progress::nudge(s, a, "auto")),
            ("bgCheck", 1, 2, |s, a| progress::nudge(s, a, "bgCheck")),
            ("resumeInterrupted", 1, 2, |s, a| {
                progress::nudge(s, a, "resumeInterrupted")
            }),
            ("resetAuto", 1, 1, |s, a| {
                drop_key(s, c"auto", a[0])?;
                undef(s)
            }),
            ("resetBg", 1, 1, |s, a| {
                drop_key(s, c"background", a[0])?;
                undef(s)
            }),
            ("resetInterrupted", 1, 1, |s, a| {
                drop_key(s, c"interrupt", a[0])?;
                undef(s)
            }),
            ("resetBgResult", 1, 1, |s, a| {
                drop_key(s, c"result", a[0])?;
                undef(s)
            }),
            ("noteBgResultInjected", 1, 1, progress::note),
            ("injectSystemMsg", 4, 4, |s, a| {
                progress::system(s, a[0], a[1], a[2], a[3])?;
                undef(s)
            }),
            ("safeInject", 2, 2, |s, a| {
                progress::deliver(s, a[0], a[1], undef(s)?, false)?;
                undef(s)
            }),
        ],
    )?;
    api.set(c"_waits", s.get(c"waits")?)?;
    api.set(c"SYS_PREFIX", s.get(c"prefix")?)?;
    Ok(api.raw())
}
