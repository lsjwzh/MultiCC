//! Resident Claude lane lifecycle and Promise sequencing. Node only supplies live transport handles.
mod api;
mod events;
mod lifecycle;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
fn yes(v: L<'_>, k: &CStr) -> Result<bool> {
    v.optional(k)?.truthy()
}
fn set(v: L<'_>, k: &CStr, b: bool) -> Result<()> {
    v.set(k, flag(v, b)?)
}
fn opt<'a>(v: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    if callable(v.optional(k)?)? {
        call(v, k, a)
    } else {
        undef(v)
    }
}
fn safe<'a>(v: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    Ok(v.catch(|| opt(v, k, a))?.unwrap_or(undef(v)?))
}
fn port<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"factory")?.get(c"ports")?, k, a)
}
fn list<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let v = array(p)?;
    call(v, c"push", a)?;
    Ok(v)
}
fn n(v: L<'_>, k: &CStr) -> Result<f64> {
    fallback(v.optional(k)?, V::Number(0.))?.number()
}
fn null_default(v: L<'_>, d: V) -> Result<L<'_>> {
    if v.nullish()? {
        v.from_value(&d)
    } else {
        Ok(v)
    }
}
fn alive(run: L<'_>) -> Result<bool> {
    run.optional(c"lane")?.optional(c"alive")?.is_true()
}
fn bg(s: L<'_>) -> Result<bool> {
    opt(s.get(c"cfg")?, c"isBackgroundActive", &[])?.truthy()
}
fn ctx<'a>(s: L<'a>, run: L<'a>, item: L<'a>) -> Result<L<'a>> {
    fields(s, &[("state", s), ("run", run), ("item", item)])
}
fn interrupted(p: L<'_>) -> Result<L<'_>> {
    let e = error_value(p, "cancelled")?;
    e.set(c"code", text(p, "SDK_INTERRUPTED")?)?;
    Ok(e)
}
fn finalizer<'a>(v: L<'a>, owner: L<'a>, run: Action) -> Result<L<'a>> {
    call(
        resolved(v)?,
        c"finally",
        &[function(owner, "cleanup", 0, 0, run)?],
    )
}
fn deferred<'a>(o: L<'a>, key: &'static CStr) -> Result<L<'a>> {
    let f = fields(o, &[("owner", o), ("key", text(o, key.to_str().unwrap())?)])?;
    o.global()?
        .get(c"Promise")?
        .construct(&[function(f, "deferred", 1, 1, |f, a| {
            f.get(c"owner")?.define_key(f.get(c"key")?, a[0])?;
            undef(f)
        })?])
}
fn timeout<'a>(p: L<'a>, cb: L<'a>, ms: L<'a>, unref: bool) -> Result<L<'a>> {
    let t = call(p.global()?, c"setTimeout", &[cb, ms])?;
    if unref {
        opt(t, c"unref", &[])?;
    }
    Ok(t)
}
fn clear_idle(s: L<'_>) -> Result<()> {
    call(s.global()?, c"clearTimeout", &[s.optional(c"idleTimer")?])?;
    s.set(c"idleTimer", null(s)?)?;
    Ok(())
}
fn later(s: L<'_>) -> Result<()> {
    call(
        s.global()?,
        c"setImmediate",
        &[function(s, "pump", 0, 0, |s, _| {
            ignored(s, || lifecycle::pump(s))?;
            undef(s)
        })?],
    )?;
    Ok(())
}
fn arm_idle(s: L<'_>) -> Result<()> {
    clear_idle(s)?;
    if yes(s, c"disposed")? || yes(s, c"current")? || !yes(s, c"run")? {
        return Ok(());
    }
    s.set(
        c"idleTimer",
        timeout(
            s,
            function(s, "idle", 0, 0, |s, _| {
                if bg(s)? {
                    arm_idle(s)?;
                } else {
                    ignored(s, || lifecycle::stop(s))?;
                }
                undef(s)
            })?,
            null_default(s.get(c"cfg")?.get(c"idleMs")?, V::Number(600000.))?,
            true,
        )?,
    )?;
    Ok(())
}
fn settle<'a>(s: L<'a>, item: L<'a>, error: L<'a>, result: L<'a>) -> Result<()> {
    if !s.get(c"current")?.equals(item)? {
        return Ok(());
    }
    call(
        s.global()?,
        c"clearTimeout",
        &[item.optional(c"cancelTimer")?],
    )?;
    opt(item.optional(c"hold")?, c"dispose", &[])?;
    s.set(c"current", null(s)?)?;
    if error.truthy()? {
        call(item, c"reject", &[error])?;
    } else {
        call(item, c"resolve", &[result])?;
    }
    arm_idle(s)?;
    later(s)
}
fn stale<'a>(s: L<'a>, run: L<'a>, cfg: L<'a>) -> Result<L<'a>> {
    if !run.truthy()? {
        return fields(
            s,
            &[
                ("routeChanged", flag(s, false)?),
                ("configChanged", flag(s, false)?),
                ("vaultStale", flag(s, false)?),
                ("stale", flag(s, false)?),
            ],
        );
    }
    let relay = yes(run, c"relay")?;
    let running = fields(
        s,
        &[
            (
                "routeUrl",
                if relay {
                    null_default(run.optional(c"routeUrl")?, V::Null)?
                } else {
                    null(s)?
                },
            ),
            (
                "routeToken",
                if relay {
                    null_default(run.optional(c"routeToken")?, V::Null)?
                } else {
                    null(s)?
                },
            ),
            (
                "fingerprint",
                null_default(run.optional(c"fingerprint")?, V::Null)?,
            ),
            (
                "vaultDigest",
                null_default(run.optional(c"vaultDigest")?, V::Null)?,
            ),
        ],
    )?;
    let env = if yes(cfg, c"env")? {
        cfg.get(c"env")?
    } else {
        fields(s, &[])?
    };
    let wanted = fields(
        s,
        &[
            (
                "routeUrl",
                null_default(env.get(c"ANTHROPIC_BASE_URL")?, V::Null)?,
            ),
            (
                "routeToken",
                null_default(env.get(c"ANTHROPIC_AUTH_TOKEN")?, V::Null)?,
            ),
            ("fingerprint", port(s, c"fingerprint", &[cfg])?),
            ("vaultDigest", port(s, c"envDigest", &[env])?),
        ],
    )?;
    let r = port(s, c"processStale", &[running, wanted])?;
    if !relay {
        set(r, c"routeChanged", false)?;
    }
    set(
        r,
        c"stale",
        r.get(c"routeChanged")?.is_true()?
            || r.get(c"configChanged")?.is_true()?
            || r.get(c"vaultStale")?.is_true()?,
    )?;
    Ok(r)
}
fn user<'a>(s: L<'a>, body: L<'a>, uuid: L<'a>) -> Result<L<'a>> {
    json_call(
        s,
        c"stringify",
        fields(
            s,
            &[
                ("type", text(s, "user")?),
                ("session_id", s.get(c"cfg")?.get(c"sessionId")?),
                ("uuid", uuid),
                ("parent_tool_use_id", null(s)?),
                (
                    "message",
                    fields(
                        s,
                        &[
                            ("role", text(s, "user")?),
                            (
                                "content",
                                list(
                                    s,
                                    &[fields(s, &[("type", text(s, "text")?), ("text", body)])?],
                                )?,
                            ),
                        ],
                    )?,
                ),
            ],
        )?,
    )
}
#[napi]
pub fn claude_sdk_stream_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(p, &[("createSdkStream", 0, 1, api::create)])?.raw())
}
