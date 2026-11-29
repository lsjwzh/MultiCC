//! Task-shell compatibility APIs. Rust owns composition, state and sequencing;
//! live host values preserve injected ports, record identity and JS exceptions.
mod artifacts;
mod code_revision;
mod first;
mod history;
mod history_context;
mod index;
mod roles;
mod store;
mod transfer;
mod workspace;

use crate::{
    host_methods::{async_result, default_object, function},
    js_live::spread,
    route_response::*,
};
use napi_derive::napi;
use std::ffi::CStr;

fn undef(p: L<'_>) -> Result<L<'_>> {
    p.from_value(&V::Undefined)
}
fn array(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Array")?.construct(&[])
}
fn map(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Map")?.construct(&[])
}
fn set(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Set")?.construct(&[])
}
fn push(a: L<'_>, v: L<'_>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
fn or<'a>(v: L<'a>, d: L<'a>) -> Result<L<'a>> {
    Ok(if v.truthy()? { v } else { d })
}
fn default<'a>(v: L<'a>, d: L<'a>) -> Result<L<'a>> {
    Ok(if v.undefined()? { d } else { v })
}
fn strval(v: L<'_>) -> Result<String> {
    Ok(string(v)?.coerce_string()?.to_string_lossy())
}
fn callable(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_function)
}
fn now(p: L<'_>) -> Result<L<'_>> {
    call(p.global()?.get(c"Date")?, c"now", &[])
}
fn iso<'a>(p: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    call(
        p.global()?.get(c"Date")?.construct(&[ms])?,
        c"toISOString",
        &[],
    )
}
fn stringify(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"JSON")?, c"stringify", &[v])
}
fn parse(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"JSON")?, c"parse", &[v])
}
fn resolve(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Promise")?, c"resolve", &[v])
}
fn then<'a>(
    pending: L<'a>,
    f: L<'a>,
    step: for<'b> fn(L<'b>, L<'b>) -> Result<L<'b>>,
) -> Result<L<'a>> {
    call(
        resolve(pending)?,
        c"then",
        &[function(f, "", 1, 1, move |f, a| step(f, a[0]))?],
    )
}
fn caught<'a>(
    pending: L<'a>,
    f: L<'a>,
    step: for<'b> fn(L<'b>, L<'b>) -> Result<L<'b>>,
) -> Result<L<'a>> {
    call(
        pending,
        c"catch",
        &[function(f, "", 1, 1, move |f, a| step(f, a[0]))?],
    )
}
fn finally<'a>(
    pending: L<'a>,
    f: L<'a>,
    step: for<'b> fn(L<'b>) -> Result<L<'b>>,
) -> Result<L<'a>> {
    call(
        pending,
        c"finally",
        &[function(f, "", 0, 0, move |f, _| step(f))?],
    )
}
fn invoke<'a>(o: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    async_result(o, || call(o, key, args))
}
fn failure(p: L<'_>, code: &str, message: &str) -> Result<napi::Error> {
    let e = p.global()?.get(c"Error")?.construct(&[text(p, message)?])?;
    e.set(c"code", text(p, code)?)?;
    e.set(c"status", num(p, 409.)?)?;
    Ok(e.throw_error())
}
fn error_value(p: L<'_>, error: napi::Error) -> Result<L<'_>> {
    match p.exception_value()? {
        Some(e) => Ok(e),
        None => p
            .global()?
            .get(c"Error")?
            .construct(&[text(p, &error.reason)?]),
    }
}
fn slice(a: L<'_>, start: f64, end: Option<f64>) -> Result<L<'_>> {
    let mut args = vec![num(a, start)?];
    if let Some(end) = end {
        args.push(num(a, end)?);
    }
    call(a, c"slice", &args)
}
fn values(a: L<'_>) -> Result<L<'_>> {
    call(a.global()?.get(c"Object")?, c"values", &[a])
}
fn list(a: L<'_>) -> Result<L<'_>> {
    call(a.global()?.get(c"Array")?, c"from", &[a])
}
fn len(a: L<'_>) -> Result<u32> {
    Ok(a.get(c"length")?.number()? as u32)
}
fn native(p: L<'_>) -> Result<L<'_>> {
    p.get(c"native")
}
fn context(p: L<'_>) -> Result<L<'_>> {
    p.get(c"context")
}
fn at(a: L<'_>, i: u32) -> Result<L<'_>> {
    a.get_key(num(a, i as f64)?)
}
fn array_of<'a>(p: L<'a>, items: &[L<'a>]) -> Result<L<'a>> {
    let a = array(p)?;
    for v in items {
        push(a, *v)?;
    }
    Ok(a)
}
fn zero(v: L<'_>) -> Result<f64> {
    let n = v.explicit_number()?;
    Ok(if n.is_nan() { 0. } else { n })
}
fn is(v: L<'_>, s: &str) -> Result<bool> {
    v.equals(text(v, s)?)
}
fn hash<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(context(p)?, c"hash", &[v])
}
fn strings<'a>(p: L<'a>, items: &[&str]) -> Result<L<'a>> {
    let a = array(p)?;
    for v in items {
        push(a, text(p, v)?)?;
    }
    Ok(a)
}
fn optional_call<'a>(o: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let f = o.get(key)?;
    if f.nullish()? {
        undef(o)
    } else {
        f.call(o, args)
    }
}

#[napi]
pub fn task_shell_ports_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            ("store", store::api(p)?),
            ("transfer", transfer::api(p)?),
            ("historyContext", history_context::api(p)?),
            ("history", history::api(p)?),
            ("index", index::api(p)?),
            ("artifacts", artifacts::api(p)?),
            ("roles", roles::api(p)?),
            ("workspace", workspace::api(p)?),
            ("first", first::api(p)?),
            ("codeRevision", code_revision::api(p)?),
        ],
    )?
    .raw())
}

fn concat<'a>(p: L<'a>, items: &[L<'a>]) -> Result<L<'a>> {
    let mut out = text(p, "")?;
    for v in items {
        out = call(out, c"concat", &[string(*v)?])?;
    }
    Ok(out)
}
