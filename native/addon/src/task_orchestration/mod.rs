//! Task orchestration owners. State transitions and composition live in Rust;
//! host-owned stores, history, writer barriers and promises remain live ports.
// Preserve JS short circuiting, including callback/read order and exceptions.
macro_rules! or {
    ($value:expr, $fallback:expr $(,)?) => {{
        let value = $value;
        if value.truthy()? {
            Ok::<_, napi::Error>(value)
        } else {
            Ok::<_, napi::Error>($fallback)
        }
    }};
}
macro_rules! coalesce {
    ($value:expr, $fallback:expr $(,)?) => {{
        let value = $value;
        if value.nullish()? {
            Ok::<_, napi::Error>($fallback)
        } else {
            Ok::<_, napi::Error>(value)
        }
    }};
}
mod actions;
mod context;
mod decisions;
mod independent;
mod operations;
mod runtime;
mod separation;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn prop<'a>(v: L<'a>, name: &str) -> Result<L<'a>> {
    v.get_key(text(v, name)?)
}
fn put<'a>(v: L<'a>, name: &str, value: L<'a>) -> Result<()> {
    v.set_key(text(v, name)?, value)
}
fn patch<'a>(v: L<'a>, items: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = spread(v)?;
    for (k, v) in items {
        put(out, k, *v)?;
    }
    Ok(out)
}
// Carry only the frozen employee assignment; profile changes affect future tasks.
fn inherit_employee(target: L<'_>, source: L<'_>) -> Result<()> {
    if source.optional(c"assigneeEmployeeId")?.truthy()? {
        for key in [
            c"assigneeEmployeeId",
            c"assigneeSnapshot",
            c"employeeRoleBinding",
        ] {
            let value = source.optional(key)?;
            if !value.undefined()? {
                target.set(key, value)?;
            }
        }
    }
    Ok(())
}
fn list(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut rows = vec![];
    v.for_each(|r| {
        rows.push(r);
        Ok(())
    })?;
    Ok(rows)
}
fn arr<'a>(s: L<'a>, items: &[L<'a>]) -> Result<L<'a>> {
    let a = array(s)?;
    for &v in items {
        push(a, v)?;
    }
    Ok(a)
}
fn push<'a>(a: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
fn strings<'a>(s: L<'a>, items: &[&str]) -> Result<L<'a>> {
    arr(
        s,
        &items
            .iter()
            .map(|v| text(s, v))
            .collect::<Result<Vec<_>>>()?,
    )
}
fn slice(v: L<'_>, start: f64, end: Option<f64>) -> Result<L<'_>> {
    let mut a = vec![num(v, start)?];
    if let Some(n) = end {
        a.push(num(v, n)?);
    }
    call(v, c"slice", &a)
}
fn length(v: L<'_>) -> Result<usize> {
    Ok(v.get(c"length")?.number()? as usize)
}
fn empty_or(v: L<'_>) -> Result<L<'_>> {
    or!(v, array(v)?)
}
fn zero(v: L<'_>) -> Result<f64> {
    let n = v.explicit_number()?;
    Ok(if n.is_nan() { 0. } else { n })
}
fn has<'a>(values: L<'a>, value: L<'a>) -> Result<bool> {
    call(values, c"includes", &[value])?.truthy()
}
fn unique(v: L<'_>) -> Result<L<'_>> {
    let set = v.global()?.get(c"Set")?.construct(&[v])?;
    call(v.global()?.get(c"Array")?, c"from", &[set])
}
fn filter<'a>(v: L<'a>, mut f: impl FnMut(L<'a>) -> Result<bool>) -> Result<L<'a>> {
    let a = array(v)?;
    for r in list(v)? {
        if f(r)? {
            push(a, r)?;
        }
    }
    Ok(a)
}
fn map<'a>(v: L<'a>, mut f: impl FnMut(L<'a>) -> Result<L<'a>>) -> Result<L<'a>> {
    let a = array(v)?;
    for r in list(v)? {
        push(a, f(r)?)?;
    }
    Ok(a)
}
fn find<'a>(v: L<'a>, mut f: impl FnMut(L<'a>) -> Result<bool>) -> Result<L<'a>> {
    for r in list(v)? {
        if f(r)? {
            return Ok(r);
        }
    }
    undef(v)
}
fn key_pair<'a>(a: L<'a>, b: L<'a>) -> Result<L<'a>> {
    text(a, &format!("{}:{}", fold_string(a)?, fold_string(b)?))
}
fn stringify(v: L<'_>) -> Result<L<'_>> {
    json_call(v, c"stringify", v)
}
fn d(s: L<'_>) -> Result<L<'_>> {
    s.get(c"deps")
}
fn binding(s: L<'_>) -> Result<L<'_>> {
    s.get(c"ports")?.get(c"binding")
}
fn b<'a>(s: L<'a>, name: &CStr) -> Result<L<'a>> {
    binding(s)?.get(name)
}
fn native(s: L<'_>) -> Result<L<'_>> {
    call(binding(s)?, c"getNative", &[])
}
fn dep<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    d(s)?.get(key)?.call_plain(args)
}
fn port<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    call(d(s)?.get(c"ports")?, key, args)
}
fn optional<'a>(o: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    if o.nullish()? {
        return undef(o);
    }
    let f = o.get(key)?;
    if f.nullish()? {
        undef(o)
    } else {
        f.call(o, args)
    }
}
fn optional_plain<'a>(o: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let f = o.get(key)?;
    if f.nullish()? {
        undef(o)
    } else {
        f.call_plain(args)
    }
}
fn capture<'a>(deps: L<'a>, keys: &[&CStr]) -> Result<L<'a>> {
    let out = fields(deps, &[])?;
    for &key in keys {
        out.set(key, deps.get(key)?)?;
    }
    Ok(out)
}
fn opt<'a>(s: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    optional(d(s)?.get(c"ports")?, key, args)
}
fn get<'a>(s: L<'a>, kind: &str, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"store")?, c"get", &[text(s, kind)?, id])
}
fn rows<'a>(s: L<'a>, kind: &str) -> Result<L<'a>> {
    call(s.get(c"store")?, c"list", &[text(s, kind)?])
}
fn set<'a>(s: L<'a>, kind: &str, id: L<'a>, row: L<'a>) -> Result<L<'a>> {
    call(s.get(c"store")?, c"set", &[text(s, kind)?, id, row])
}
fn remove<'a>(s: L<'a>, kind: &str, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"store")?, c"remove", &[text(s, kind)?, id])
}
fn rule<'a>(s: L<'a>, input: L<'a>) -> Result<L<'a>> {
    call(s.get(c"store")?, c"rule", &[input])
}
fn hash<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(b(s, c"taskShellContext")?, c"hash", &[value])
}
fn id_hash<'a>(s: L<'a>, prefix: &str, value: L<'a>, len: f64) -> Result<L<'a>> {
    call(
        text(s, prefix)?,
        c"concat",
        &[slice(hash(s, value)?, 0., Some(len))?],
    )
}
fn clock(s: L<'_>) -> Result<L<'_>> {
    call(s.global()?.get(c"Date")?, c"now", &[])
}
fn time(s: L<'_>) -> Result<L<'_>> {
    s.get(c"now")?.call_plain(&[])
}
fn failure<'a>(s: L<'a>, code: &str, message: &str, status: f64) -> Result<napi::Error> {
    let e = error_value(s, message)?;
    e.set(c"code", text(s, code)?)?;
    e.set(c"status", num(s, status)?)?;
    Ok(e.throw_error())
}
fn fail(s: L<'_>, code: &str) -> Result<napi::Error> {
    failure(s, code, code, 409.)
}
fn valid_id(v: L<'_>) -> Result<bool> {
    if v.kind()? != sys::ValueType::napi_string {
        return Ok(false);
    }
    let re = v
        .global()?
        .get(c"RegExp")?
        .construct(&[text(v, "^[\\w.:-]{1,160}$")?])?;
    call(re, c"test", &[v])?.truthy()
}
fn safe_code<'a>(e: L<'a>, fallback: &str) -> Result<L<'a>> {
    let code = string(or!(e.optional(c"code")?, text(e, "")?)?)?;
    let re = e
        .global()?
        .get(c"RegExp")?
        .construct(&[text(e, "^[A-Za-z][A-Za-z0-9_.-]{0,99}$")?])?;
    if call(re, c"test", &[code])?.truthy()? {
        Ok(code)
    } else {
        text(e, fallback)
    }
}
fn caught<'a>(s: L<'a>, error: &napi::Error) -> Result<L<'a>> {
    match s.exception_value()? {
        Some(value) => Ok(value),
        None => error_value(s, &error.reason),
    }
}
fn warn<'a>(s: L<'a>, prefix: &str, e: L<'a>) -> Result<()> {
    call(
        s.global()?.get(c"console")?,
        c"warn",
        &[text(s, prefix)?, e],
    )?;
    Ok(())
}
fn transaction<'a>(s: L<'a>, f: L<'a>, run: Action) -> Result<L<'a>> {
    call(
        s.get(c"store")?,
        c"transaction",
        &[function(f, "transaction", 0, 0, run)?],
    )
}
fn frame<'a>(s: L<'a>, items: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let f = fields(s, &[("owner", s)])?;
    for (k, v) in items {
        put(f, k, *v)?;
    }
    Ok(f)
}
fn frame_owner(f: L<'_>) -> Result<L<'_>> {
    f.get(c"owner")
}
fn flight<'a>(s: L<'a>, key: L<'a>, pending: L<'a>) -> Result<L<'a>> {
    let flights = s.get(c"flights")?;
    call(flights, c"set", &[key, pending])?;
    let f = frame(s, &[("key", key)])?;
    call(
        pending,
        c"finally",
        &[function(f, "releaseFlight", 0, 0, |f, _| {
            call(
                frame_owner(f)?.get(c"flights")?,
                c"delete",
                &[f.get(c"key")?],
            )?;
            undef(f)
        })?],
    )
}
fn state<'a>(p: L<'a>, deps: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("ports", p),
            ("deps", deps),
            ("store", deps.get(c"store")?),
            ("flights", p.global()?.get(c"Map")?.construct(&[])?),
            ("timer", null(p)?),
            (
                "now",
                or!(
                    deps.get(c"now")?,
                    function(p, "now", 0, 0, |p, _| clock(p))?
                )?,
            ),
        ],
    )
}
fn sort_newest<'a>(v: L<'a>, key: &'static str) -> Result<L<'a>> {
    call(
        v,
        c"sort",
        &[function(v, "", 2, 2, move |v, a| {
            num(v, zero(prop(a[1], key)?)? - zero(prop(a[0], key)?)?)
        })?],
    )
}
fn start_timer<'a>(s: L<'a>, interval: L<'a>, run: Action) -> Result<L<'a>> {
    let p = s.get(c"ports")?;
    let timer = call(
        p,
        c"setInterval",
        &[function(s, "tick", 0, 0, run)?, interval],
    )?;
    s.set(c"timer", timer)?;
    if callable(timer.get(c"unref")?)? {
        call(timer, c"unref", &[])?;
    }
    Ok(timer)
}
fn stop_timer(s: L<'_>) -> Result<L<'_>> {
    let t = s.get(c"timer")?;
    if t.truthy()? {
        call(s.get(c"ports")?, c"clearInterval", &[t])?;
    }
    s.set(c"timer", null(s)?)?;
    undef(s)
}
#[napi]
pub fn task_orchestration_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            ("runtime", runtime::api(p)?),
            ("context", context::api(p)?),
            ("operations", operations::api(p)?),
            ("decisions", decisions::api(p)?),
            ("independent", independent::api(p)?),
            ("separation", separation::api(p)?),
            ("actions", actions::api(p)?),
        ],
    )?
    .raw())
}
