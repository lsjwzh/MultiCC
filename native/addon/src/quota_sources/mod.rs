//! Browser-backed quota sources. Rust owns policy, parsing and lifecycle.
//! The injected SDK objects preserve live sockets, AbortSignals and test doubles.
mod chrome;
mod codex;
mod managed;
mod parse;
mod relay;
mod vendors;
mod zen;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn module<'a>(p: L<'a>, key: &CStr) -> Result<L<'a>> {
    ports(p)?.get(c"modules")?.get(key)
}
fn ctx<'a>(p: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let o = fields(p, pairs)?;
    o.set(c"ports", ports(p)?)?;
    Ok(o)
}
fn env(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"process")?.get(c"env")
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(string(v)?, c"trim", &[])
}
fn lower(v: L<'_>) -> Result<L<'_>> {
    call(string(v)?, c"toLowerCase", &[])
}
fn empty(v: L<'_>) -> Result<L<'_>> {
    string(or(v, text(v, "")?)?)
}
fn finite_number(v: L<'_>) -> Result<L<'_>> {
    let n = v.explicit_number()?;
    if n.is_finite() {
        num(v, n)
    } else {
        null(v)
    }
}
fn number_default(v: L<'_>, n: f64) -> Result<f64> {
    if v.undefined()? {
        Ok(n)
    } else {
        v.explicit_number()
    }
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    let f = p.get(c"now")?;
    if callable(f)? {
        f.call_plain(&[])
    } else {
        date_now(p)
    }
}
fn env_number<'a>(p: L<'a>, key: &CStr, n: f64) -> Result<L<'a>> {
    num(p, or(env(p)?.get(key)?, num(p, n)?)?.explicit_number()?)
}
fn path_join<'a>(p: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    call(ports(p)?.get(c"path")?, c"join", args)
}
fn home(p: L<'_>) -> Result<L<'_>> {
    call(ports(p)?.get(c"os")?, c"homedir", &[])
}
fn data_dir(p: L<'_>) -> Result<L<'_>> {
    or(
        env(p)?.get(c"MULTICC_DATA_DIR")?,
        path_join(p, &[home(p)?, text(p, ".multicc")?])?,
    )
}
fn status<'a>(p: L<'a>, kind: &str, message: &str) -> Result<L<'a>> {
    fields(
        p,
        &[("status", text(p, kind)?), ("error", text(p, message)?)],
    )
}
fn failure<'a>(p: L<'a>, kind: &str, e: L<'a>, fallback: &str) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("status", text(p, kind)?),
            ("error", or(e.optional(c"message")?, text(p, fallback)?)?),
        ],
    )
}
fn coded<'a>(p: L<'a>, code: &str, message: &str) -> Result<L<'a>> {
    let e = error_value(p, message)?;
    e.set(c"code", text(p, code)?)?;
    Ok(e)
}
fn clear_timer<'a>(p: L<'a>, key: &CStr) -> Result<()> {
    let t = p.get(key)?;
    if t.truthy()? {
        p.global()?.get(c"clearTimeout")?.call_plain(&[t])?;
        p.set(key, null(p)?)?;
    }
    Ok(())
}
fn timer<'a>(p: L<'a>, key: &CStr, ms: L<'a>, run: Action, unref: bool) -> Result<()> {
    let t = p
        .global()?
        .get(c"setTimeout")?
        .call_plain(&[function(p, "quotaTimer", 0, 0, run)?, ms])?;
    p.set(key, t)?;
    if unref && callable(t.get(c"unref")?)? {
        call(t, c"unref", &[])?;
    }
    Ok(())
}
fn on<'a>(handle: L<'a>, event: &str, p: L<'a>, run: Action) -> Result<()> {
    call(
        handle,
        c"on",
        &[text(p, event)?, function(p, "quotaEvent", 1, 1, run)?],
    )?;
    Ok(())
}
fn ignore<'a>(p: L<'a>, handle: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<()> {
    p.catch(|| call(handle, key, args))?;
    Ok(())
}
fn promise(p: L<'_>) -> Result<L<'_>> {
    let f = function(p, "quotaPromise", 2, 2, |p, a| {
        p.set(c"resolve", a[0])?;
        p.set(c"reject", a[1])?;
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[f])
}
fn settle<'a>(p: L<'a>, value: L<'a>, reject: bool) -> Result<L<'a>> {
    if !p.get(c"settled")?.truthy()? {
        p.set(c"settled", flag(p, true)?)?;
        call(p, if reject { c"reject" } else { c"resolve" }, &[value])?;
    }
    undef(p)
}
fn finally<'a>(job: L<'a>, p: L<'a>, run: Action) -> Result<L<'a>> {
    call(job, c"finally", &[function(p, "quotaFinally", 0, 0, run)?])
}
fn read_json<'a>(p: L<'a>, file: L<'a>, jsonc: bool) -> Result<L<'a>> {
    let result = p.catch(|| {
        let mut raw = call(
            ports(p)?.get(c"fs")?,
            c"readFileSync",
            &[file, text(p, "utf8")?],
        )?;
        if jsonc {
            raw = replace(raw, r"/\*[\s\S]*?\*/", "g", "")?;
            raw = replace(raw, r"^\s*//.*$", "gm", "")?;
        }
        parse(raw)
    })?;
    Ok(result.unwrap_or(null(p)?))
}
fn fetch<'a>(p: L<'a>, url: L<'a>, init: L<'a>, ms: L<'a>, f: L<'a>) -> Result<L<'a>> {
    let ctrl = p.global()?.get(c"AbortController")?.construct(&[])?;
    p.set(c"ctrl", ctrl)?;
    init.set(c"signal", ctrl.get(c"signal")?)?;
    timer(
        p,
        c"fetchTimer",
        ms,
        |p, _| call(p.get(c"ctrl")?, c"abort", &[]),
        false,
    )?;
    let job = async_result(p, || f.call_plain(&[url, init]))?;
    finally(job, p, |p, _| {
        clear_timer(p, c"fetchTimer")?;
        undef(p)
    })
}
#[napi]
pub fn quota_initialize_chrome_error(
    env: Env,
    error: Unknown<'_>,
    tried: Unknown<'_>,
) -> Result<()> {
    let error = L::new(&env, error);
    let tried = L::new(&env, tried);
    error.set(c"name", text(error, "ChromeUnavailableError")?)?;
    error.set(c"code", text(error, "chrome_unavailable")?)?;
    error.set(
        c"tried",
        if tried.is_array()? {
            tried
        } else {
            array(error)?
        },
    )
}
#[napi]
pub fn quota_sources_api(env: Env, ports_value: Unknown<'_>) -> Result<sys::napi_value> {
    let port = L::new(&env, ports_value);
    let modules = obj(port)?;
    port.set(c"modules", modules)?;
    let p = fields(port, &[("ports", port)])?;
    modules.set(c"relay", relay::api(p)?)?;
    modules.set(c"chrome", chrome::api(p)?)?;
    modules.set(c"managed", managed::api(p)?)?;
    modules.set(c"zen", zen::api(p)?)?;
    modules.set(c"codex", codex::api(p)?)?;
    for kind in ["kimi", "aliyun", "opencode", "qoder", "claude"] {
        modules.set_key(text(p, kind)?, vendors::api(p, kind)?)?;
    }
    let claude = modules.get(c"claude")?;
    call(
        port.get(c"queue")?,
        c"configureClaudeUsageQueue",
        &[fields(
            p,
            &[("fetchUsage", claude.get(c"fetchClaudeUsage")?)],
        )?],
    )?;
    Ok(modules.raw())
}

fn strv(v: L<'_>) -> Result<String> {
    fold_string(v)
}
