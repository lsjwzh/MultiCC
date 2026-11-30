//! Capability-scoped routing for local and paired sessions. A short-lived job
//! owns each call's captured context across asynchronous store/host operations.
mod admission;
mod dispatch;
mod external;
mod remote;
mod status;
mod tools;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

const MAX_MESSAGE: usize = 256 * 1024;
const MAX_RESULT: usize = 512 * 1024;
const CAP_TTL: f64 = 8. * 3600000.;
const DEFAULT_TIMEOUT: f64 = 3600000.;
const MAX_TIMEOUT: f64 = 6. * DEFAULT_TIMEOUT;
const TERMINAL: [&str; 4] = ["completed", "failed", "interrupted", "cancelled"];

fn invalid<T>(p: L<'_>, msg: &str) -> Result<T> {
    fail(p, "invalid_arguments", msg, 400)
}
fn fail<T>(p: L<'_>, code: &str, msg: &str, status: i32) -> Result<T> {
    Err(p
        .get(c"host")?
        .get(c"RouterToolError")?
        .construct(&[text(p, code)?, text(p, msg)?, num(p, status.into())?])?
        .throw_error())
}
fn trimmed(v: L<'_>) -> Result<L<'_>> {
    call(
        string(if v.nullish()? { text(v, "")? } else { v })?,
        c"trim",
        &[],
    )
}
fn id<'a>(p: L<'a>, v: L<'a>, field: &str) -> Result<L<'a>> {
    let value = trimmed(v)?;
    if !matches(value, "^[A-Za-z0-9._:-]{1,256}$")? {
        return invalid(p, &format!("{field} is invalid"));
    }
    Ok(value)
}
fn clean<'a>(p: L<'a>, v: L<'a>, field: &str, max: usize) -> Result<L<'a>> {
    let v = trimmed(v)?;
    if !v.truthy()? {
        return invalid(p, &format!("{field} is required"));
    }
    if length(v)? as usize > max {
        return fail(
            p,
            "payload_too_large",
            &format!("{field} exceeds {max} characters"),
            413,
        );
    }
    Ok(v)
}
fn absent(v: L<'_>) -> Result<L<'_>> {
    or(v, null(v)?)
}
fn string_or_empty(v: L<'_>) -> Result<L<'_>> {
    string(fallback(v, "".into())?)
}
fn opt_text<'a>(p: L<'a>, v: L<'a>, field: &str, max: usize) -> Result<L<'a>> {
    if !trimmed(v)?.truthy()? {
        return text(p, "");
    }
    clean(p, v, field, max)
}
fn args(j: L<'_>) -> Result<L<'_>> {
    j.get(c"args")
}
fn rt(j: L<'_>) -> Result<L<'_>> {
    j.get(c"runtime")
}
fn ctx(j: L<'_>) -> Result<L<'_>> {
    j.get(c"context")
}
fn caller(j: L<'_>) -> Result<L<'_>> {
    ctx(j)?.get(c"sessionId")
}
fn opts(j: L<'_>) -> Result<L<'_>> {
    rt(j)?.get(c"options")
}
fn port<'a>(j: L<'a>, method: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    opts(j)?.get(method)?.call_plain(a)
}
fn ops<'a>(j: L<'a>, method: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(opts(j)?.get(c"operations")?, method, a)
}
fn allowed(j: L<'_>, keys: &[&str]) -> Result<()> {
    allow(rt(j)?, args(j)?, keys)
}
fn allow(p: L<'_>, value: L<'_>, allowed: &[&str]) -> Result<()> {
    keys(value)?.for_each(|v| {
        let k = s(v)?;
        if allowed.contains(&k.as_str()) {
            Ok(())
        } else {
            invalid(p, &format!("{k} is not accepted by this tool"))
        }
    })
}
fn term(v: L<'_>) -> Result<bool> {
    Ok(v.string()?
        .is_some_and(|s| TERMINAL.contains(&s.as_str_lossy().as_ref())))
}
fn fallback_number(v: L<'_>, d: f64) -> Result<f64> {
    if v.nullish()? {
        Ok(d)
    } else {
        v.explicit_number()
    }
}
fn stable<'a>(p: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    let values = array(p)?;
    for &v in parts {
        push(
            values,
            if v.nullish()? {
                text(p, "")?
            } else {
                string(v)?
            },
        )?;
    }
    let hash = call(
        p.get(c"options")?.get(c"cryptoImpl")?,
        c"createHash",
        &[text(p, "sha256")?],
    )?;
    let updated = call(hash, c"update", &[join(values, "\0")?, text(p, "utf8")?])?;
    slice(call(updated, c"digest", &[text(p, "hex")?])?, 0., Some(24.))
}
fn now_ms(p: L<'_>) -> Result<f64> {
    p.get(c"options")?
        .get(c"now")?
        .call_plain(&[])?
        .explicit_number()
}
fn noop<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
fn ok_obj(j: L<'_>) -> Result<L<'_>> {
    fields(j, &[("ok", flag(j, true)?)])
}
fn ok_fields<'a>(j: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = ok_obj(j)?;
    for (key, value) in pairs {
        out.set_key(text(j, key)?, *value)?;
    }
    Ok(out)
}
fn path_id<'a>(p: L<'a>, prefix: &str, value: L<'a>, suffix: &str) -> Result<L<'a>> {
    cat(
        p,
        &[
            text(p, prefix)?,
            p.global()?
                .get(c"encodeURIComponent")?
                .call_plain(&[value])?,
            text(p, suffix)?,
        ],
    )
}

fn turn_fields<'a>(p: L<'a>, v: L<'a>, out: L<'a>) -> Result<()> {
    for (key, field) in [
        (c"turnId", "turnId"),
        (c"originDispatchId", "originDispatchId"),
        (c"taskId", "taskId"),
        (c"taskSource", "taskSource"),
    ] {
        let val = v.get(key)?;
        out.set(
            key,
            if val.truthy()? {
                id(p, val, field)?
            } else {
                null(p)?
            },
        )?;
    }
    out.set(
        c"requestId",
        slice(trimmed(v.get(c"requestId")?)?, 0., Some(256.))?,
    )?;
    out.set(
        c"userText",
        slice(
            string_or_empty(v.get(c"userText")?)?,
            0.,
            Some(MAX_MESSAGE as f64),
        )?,
    )?;
    out.set(c"taskStart", flag(p, v.get(c"taskStart")?.is_true()?)?)
}

fn base_url(v: L<'_>) -> Result<L<'_>> {
    let val = trimmed(v)?;
    let Some(u) = v.catch(|| v.global()?.get(c"URL")?.construct(&[val]))? else {
        return text(v, "");
    };
    if !["http:", "https:"].contains(&s(u.get(c"protocol")?)?.as_str()) {
        return text(v, "");
    }
    for k in [c"username", c"password", c"search", c"hash"] {
        if u.get(k)?.truthy()? {
            return text(v, "");
        }
    }
    replace(call(u, c"toString", &[])?, "/+$", "", "")
}

fn issue<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opt = p.get(c"options")?;
    let v = default_object(a[0])?;
    let sid = v.get(c"sessionId")?;
    if !get(opt.get(c"records")?, sid)?.truthy()? {
        return fail(p, "session_not_found", "caller session not found", 404);
    }
    let token = call(
        call(opt.get(c"cryptoImpl")?, c"randomBytes", &[num(p, 32.)?])?,
        c"toString",
        &[text(p, "base64url")?],
    )?;
    let current = fields(
        p,
        &[
            ("sessionId", string(sid)?),
            ("dynamic", flag(p, v.get(c"dynamic")?.is_true()?)?),
            ("baseUrl", base_url(v.get(c"baseUrl")?)?),
            (
                "expiresAt",
                num(p, now_ms(p)? + opt.get(c"capabilityTtlMs")?.number()?)?,
            ),
        ],
    )?;
    turn_fields(p, v, current)?;
    put(p.get(c"caps")?, token, current.freeze()?)?;
    Ok(token)
}

fn context_for<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let k = string_or_empty(a[0])?;
    let caps = p.get(c"caps")?;
    let c = get(caps, k)?;
    if !c.truthy()? {
        return fail(p, "invalid_capability", "router capability is invalid", 401);
    }
    if c.get(c"expiresAt")?.number()? <= now_ms(p)? {
        delete(caps, k)?;
        return fail(
            p,
            "expired_capability",
            "router capability has expired",
            401,
        );
    }
    let opt = p.get(c"options")?;
    let sid = c.get(c"sessionId")?;
    if !get(opt.get(c"records")?, sid)?.truthy()? {
        return fail(
            p,
            "session_not_found",
            "caller session no longer exists",
            404,
        );
    }
    if !c.get(c"dynamic")?.is_true()? {
        return Ok(c);
    }
    let active = opt.get(c"resolveContext")?.call_plain(&[sid])?;
    if !active.optional(c"turnId")?.truthy()? {
        return fail(
            p,
            "turn_not_active",
            "router tools require an active turn",
            409,
        );
    }
    let out = spread(c)?;
    turn_fields(p, active, out)?;
    out.freeze()
}

fn create<'a>(host: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = spread(default_object(a[0])?)?;
    let nil = function(null(host)?, "empty", 0, 0, constant)?;
    for (key, value) in [
        (c"now", host.get(c"now")?),
        (c"cryptoImpl", host.get(c"crypto")?),
        (c"setTimeoutFn", host.get(c"setTimeout")?),
        (c"clearTimeoutFn", host.get(c"clearTimeout")?),
        (c"resolveContext", nil),
        (c"getTaskContext", nil),
        (c"onAdmitted", nil),
        (
            c"listSecrets",
            function(host, "list", 0, 0, |p, _| array(p))?,
        ),
        (
            c"subscribeDispatchProgress",
            function(nil, "subscribe", 0, 0, constant)?,
        ),
        (c"schedulerStatus", nil),
        (c"onDispatchCancelled", nil),
        (c"pollIntervalMs", num(host, 250.)?),
        (c"capabilityTtlMs", num(host, CAP_TTL)?),
    ] {
        if o.get(key)?.undefined()? {
            o.set(key, value)?;
        }
    }
    let operations = o.get(c"operations")?;
    for (valid, msg) in [
        (
            callable(o.get(c"records")?.optional(c"get")?)?,
            "records map is required",
        ),
        (
            callable(o.get(c"dispatchToSession")?)?,
            "dispatchToSession port is required",
        ),
        (
            callable(operations.optional(c"get")?)? && callable(operations.optional(c"list")?)?,
            "operations get/list ports are required",
        ),
        (
            callable(o.get(c"completeDispatch")?)?,
            "completeDispatch port is required",
        ),
        (
            callable(o.get(c"recordUserInput")?)?,
            "recordUserInput port is required",
        ),
        (
            callable(o.get(c"registerExternalWait")?)?
                && callable(o.get(c"getExternalWait")?)?
                && callable(o.get(c"listExternalWaits")?)?
                && callable(o.get(c"cancelExternalWait")?)?,
            "durable external wait ports are required",
        ),
        (
            callable(o.get(c"subscribeDispatchProgress")?)?,
            "dispatch progress subscription port is required",
        ),
    ] {
        if !valid {
            return Err(host.type_error(&format!("[router-tool-runtime] {msg}")));
        }
    }
    let cm = o.get(c"crossMachineBridge")?;
    let cm = if cm.truthy()? {
        cm
    } else {
        host.get(c"connect")?.call_plain(&[o.get(c"dataRoot")?])?
    };
    let p = fields(
        host,
        &[
            ("host", host),
            ("options", o),
            ("caps", map(host)?),
            ("cm", cm),
            ("watches", map(host)?),
            ("listeners", map(host)?),
        ],
    )?;
    defaulted_methods(
        p,
        &[
            ("issueContext", 0, 1, issue),
            ("contextFor", 1, 1, context_for),
            ("capabilityExpiresAt", 1, 1, |p, a| {
                get(p.get(c"caps")?, a[0])?.optional(c"expiresAt")
            }),
            ("revoke", 1, 1, |p, a| {
                if a[0].truthy()? {
                    delete(p.get(c"caps")?, string(a[0])?)?;
                }
                undef(p)
            }),
            ("clear", 0, 0, |p, _| {
                clear(p.get(c"caps")?)?;
                remote::clear_watches(p)?;
                undef(p)
            }),
            ("execute", 2, 4, tools::execute),
            ("recoverRemoteDispatch", 1, 1, remote::recover_dispatch),
        ],
    )?
    .freeze()
}

#[napi]
pub fn router_tool_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let host = L::new(&env, ports);
    let states = set(host)?;
    for state in TERMINAL {
        call(states, c"add", &[text(host, state)?])?;
    }
    Ok(fields(
        host,
        &[
            (
                "createRouterToolRuntime",
                function(host, "createRouterToolRuntime", 0, 1, create)?,
            ),
            ("RouterToolError", host.get(c"RouterToolError")?),
            ("DEFAULT_CAPABILITY_TTL_MS", num(host, CAP_TTL)?),
            ("DEFAULT_MASTER_TIMEOUT_MS", num(host, DEFAULT_TIMEOUT)?),
            ("MAX_MASTER_TIMEOUT_MS", num(host, MAX_TIMEOUT)?),
            ("TERMINAL_OPERATION_STATES", states),
        ],
    )?
    .raw())
}

fn must_ok<'a>(p: L<'a>, result: L<'a>, code: &str, message: &str) -> Result<L<'a>> {
    if !result.optional(c"ok")?.is_true()? {
        return fail(
            p,
            &s(fallback(result.optional(c"code")?, code.into())?)?,
            &s(fallback(result.optional(c"error")?, message.into())?)?,
            409,
        );
    }
    Ok(result)
}

pub(crate) const SYNC_RELAY:&str="\n---\n[Sync relay] The host is streaming the reasoning/thinking this turn emits explicitly, plus safe dialogue progress, straight back to the dispatcher.\nJust complete the task normally and give your final answer; no receipt tool call is needed.";
