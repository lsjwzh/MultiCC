//! Rust-owned continuations over injected Node SDK handles. The binding only
//! supplies module lookup and isolate-local objects; it owns no port policy.
mod apk;
mod cdpd;
pub(crate) mod comparison;
mod cpr;
mod doctor;
mod errors;
mod hibernation;
mod iteration;
mod ops;
mod provider;
mod router_io;
mod router_runtime;
mod voice;
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;

fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn binding(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"binding")
}
fn native(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"native")
}
fn process(p: L<'_>) -> Result<L<'_>> {
    ports(p)?.get(c"process")
}
fn require<'a>(p: L<'a>, name: &str) -> Result<L<'a>> {
    ports(p)?.get(c"require")?.call_plain(&[text(p, name)?])
}
fn state<'a>(p: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let value = fields(p, pairs)?;
    value.set(c"ports", ports(p)?)?;
    Ok(value)
}
fn factory<'a>(p: L<'a>, name: &CStr, input: L<'a>) -> Result<L<'a>> {
    call(native(p)?, name, &[input])
}
fn promise(p: L<'_>, executor: Action) -> Result<L<'_>> {
    p.global()?
        .get(c"Promise")?
        .construct(&[function(p, "", 2, 2, executor)?])
}
fn callbacks<'a>(p: L<'a>, a: &[L<'a>]) -> Result<()> {
    p.set(c"resolve", a[0])?;
    p.set(c"reject", a[1])?;
    Ok(())
}
fn no_op<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    undef(p)
}
fn timer<'a>(p: L<'a>, action: Action, delay: L<'a>) -> Result<L<'a>> {
    p.global()?
        .get(c"setTimeout")?
        .call_plain(&[function(p, "", 0, 0, action)?, delay])
}
fn clear_timer<'a>(p: L<'a>, key: &CStr) -> Result<()> {
    p.global()?
        .get(c"clearTimeout")?
        .call_plain(&[p.get(key)?])?;
    Ok(())
}
fn optional_call<'a>(receiver: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    let f = receiver.get(key)?;
    if f.nullish()? {
        undef(receiver)
    } else {
        f.call(receiver, a)
    }
}
fn unref(v: L<'_>) -> Result<()> {
    if !v.nullish()? {
        optional_call(v, c"unref", &[])?;
    }
    Ok(())
}
fn join_path<'a>(p: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(require(p, "node:path")?, c"join", parts)
}
fn numeric_left_add<'a>(left: L<'a>, other: L<'a>) -> Result<L<'a>> {
    let mut value = other;
    if object(value)? || callable(value)? {
        let exotic = value.get_key(value.global()?.get(c"Symbol")?.get(c"toPrimitive")?)?;
        if !exotic.nullish()? {
            value = exotic.call(other, &[text(other, "default")?])?;
        } else {
            for key in [c"valueOf", c"toString"] {
                let f = other.get(key)?;
                if callable(f)? {
                    let result = f.call(other, &[])?;
                    if !object(result)? && !callable(result)? {
                        value = result;
                        break;
                    }
                }
            }
        }
        if object(value)? || callable(value)? {
            return Err(value.type_error("Cannot convert object to primitive value"));
        }
    }
    if left.kind()? == sys::ValueType::napi_string || value.kind()? == sys::ValueType::napi_string {
        cat(left, &[left, value])
    } else {
        num(left, left.number()? + value.number()?)
    }
}
fn finally<'a>(job: L<'a>, owner: L<'a>, action: Action) -> Result<L<'a>> {
    call(job, c"finally", &[function(owner, "", 0, 0, action)?])
}
fn getter<'a>(
    object: L<'a>,
    name: &str,
    owner: L<'a>,
    action: impl for<'b> Fn(L<'b>, &mut [L<'b>]) -> Result<L<'b>> + 'static,
) -> Result<()> {
    call(
        object.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            object,
            text(object, name)?,
            fields(
                object,
                &[
                    ("get", function(owner, "get", 0, 0, action)?),
                    ("enumerable", flag(object, true)?),
                    ("configurable", flag(object, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}
// Settle the original task from an await continuation. Returning a chained
// Promise from async_result adds adoption jobs and changes lock visibility.
fn start_task(p: L<'_>, run: Action) -> Result<L<'_>> {
    let executor = function(p, "", 2, 2, move |p, a| {
        callbacks(p, a)?;
        run(p, &mut [])?;
        undef(p)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
fn complete<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    p.get(c"resolve")?.call_plain(&[value])?;
    undef(p)
}
fn reject_task<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    p.get(c"reject")?.call_plain(&[a[0]])?;
    undef(p)
}
fn await_into<'a>(p: L<'a>, value: L<'a>, ok: Action, failed: Action) -> Result<L<'a>> {
    let promise = ports(p)?
        .get(c"awaitResolve")?
        .call(ports(p)?.get(c"Promise")?, &[value])?;
    let success = function(p, "", 1, 1, move |p, a| match ok(p, a) {
        Ok(_) => undef(p),
        Err(error) => reject_task(p, &mut [caught_value(p, error)?]),
    })?;
    let failure = function(p, "", 1, 1, move |p, a| match failed(p, a) {
        Ok(_) => undef(p),
        Err(error) => reject_task(p, &mut [caught_value(p, error)?]),
    })?;
    call(promise, c"then", &[success, failure])?;
    undef(p)
}
fn variadic<'a>(p: L<'a>, name: &'static str, length: usize, action: Action) -> Result<L<'a>> {
    let env = crate::host_methods::env(p);
    Ok(L::from_raw(
        p.env(),
        crate::host_methods::variadic_method(&env, p, name, length, action)?.raw(),
    ))
}
fn proxy_member<'a>(p: L<'a>, target: L<'a>, key: L<'a>) -> Result<L<'a>> {
    let value = call(p.global()?.get(c"Reflect")?, c"get", &[target, key, target])?;
    if callable(value)? {
        call(value, c"bind", &[target])
    } else {
        Ok(value)
    }
}
fn make<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cache = ports(p)?.get(c"instances")?;
    let cache = if cache.undefined()? {
        let cache = obj(p)?;
        ports(p)?.set(c"instances", cache)?;
        cache
    } else {
        cache
    };
    let key = string(a[0])?;
    let cached = cache.get_key(key)?;
    if !cached.undefined()? {
        return Ok(cached);
    }
    let value = match s(key)?.as_str() {
        "apkDistribution" => factory(p, c"apkDistributionApi", apk::api(p)?),
        "cdpdPorts" => cdpd::api(p),
        "opsProcess" => ops::api(p),
        "doctorPost" => doctor::api(p),
        "sessionHibernation" => hibernation::api(p),
        "routerToolRuntime" => router_runtime::api(p),
        "secretTools" => router_io::secret_tools(p),
        "routerToolHost" => router_io::host(p),
        "rustCpr"
        | "providerRouterRuntime"
        | "providerRouterPort"
        | "providerOAuthRecovery"
        | "providerProxyGuard"
        | "providerStallWatch"
        | "cliKeyAccounts"
        | "sessionProbe"
        | "cliTools"
        | "cliSwitchHost"
        | "cliSwitch"
        | "sessionPolicy" => provider::api(p, &s(a[0])?),
        "cprStreamPorts" => cpr::api(p),
        key => voice::api(p, key),
    }?;
    cache.set_key(key, value)?;
    Ok(value)
}
#[napi]
pub fn runtime_bridge_ports_api(env: Env, input: Unknown<'_>) -> Result<sys::napi_value> {
    let input = L::new(&env, input);
    let promise = input.global()?.get(c"Promise")?;
    input.set(c"Promise", promise)?;
    input.set(c"awaitResolve", promise.get(c"resolve")?)?;
    let p = fields(input, &[("ports", input)])?;
    Ok(methods(p, &[("make", 1, make)])?.raw())
}
