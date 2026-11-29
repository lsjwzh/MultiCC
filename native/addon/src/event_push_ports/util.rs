//! Live host values retain callback receivers, object identity and Promise order.
pub(super) use crate::host_api::*;
use std::ffi::CStr;

pub(super) fn obj(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[])
}
pub(super) fn map(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Map")?.construct(&[])
}
pub(super) fn set(p: L<'_>) -> Result<L<'_>> {
    p.global()?.get(c"Set")?.construct(&[])
}
pub(super) fn root(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
pub(super) fn registry(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"registry")
}
pub(super) fn or<'a>(v: L<'a>, d: L<'a>) -> Result<L<'a>> {
    Ok(if v.truthy()? { v } else { d })
}
pub(super) fn coalesce<'a>(v: L<'a>, d: L<'a>) -> Result<L<'a>> {
    Ok(if v.nullish()? { d } else { v })
}
pub(super) fn s(v: L<'_>) -> Result<String> {
    fold_string(v)
}
pub(super) fn eq(v: L<'_>, value: &str) -> Result<bool> {
    v.equals(text(v, value)?)
}
pub(super) fn truth(v: L<'_>) -> Result<bool> {
    v.is_true()
}
pub(super) fn length(v: L<'_>) -> Result<u32> {
    Ok(v.get(c"length")?.number()? as u32)
}
pub(super) fn push<'a>(a: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
pub(super) fn array_of<'a>(p: L<'a>, values: &[L<'a>]) -> Result<L<'a>> {
    let a = array(p)?;
    for v in values {
        push(a, *v)?;
    }
    Ok(a)
}
pub(super) fn strings<'a>(p: L<'a>, values: &[&str]) -> Result<L<'a>> {
    let a = array(p)?;
    for v in values {
        push(a, text(p, v)?)?;
    }
    Ok(a)
}
pub(super) fn list(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Array")?, c"from", &[v])
}
pub(super) fn entries(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"entries", &[v])
}
pub(super) fn keys(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"keys", &[v])
}
pub(super) fn values(v: L<'_>) -> Result<L<'_>> {
    call(v.global()?.get(c"Object")?, c"values", &[v])
}
pub(super) fn own<'a>(v: L<'a>, key: L<'a>) -> Result<bool> {
    call(v.global()?.get(c"Object")?, c"hasOwn", &[v, key])?.truthy()
}
pub(super) fn copy<'a>(v: L<'a>, pairs: &[(&str, L<'a>)]) -> Result<L<'a>> {
    let out = spread(v)?;
    for (k, value) in pairs {
        out.set_key(text(v, k)?, *value)?;
    }
    Ok(out)
}
pub(super) fn merged<'a>(p: L<'a>, sources: &[L<'a>]) -> Result<L<'a>> {
    let out = obj(p)?;
    for source in sources {
        out.spread_from(*source)?;
    }
    Ok(out)
}
pub(super) fn slice(a: L<'_>, start: f64, end: Option<f64>) -> Result<L<'_>> {
    let mut args = vec![num(a, start)?];
    if let Some(end) = end {
        args.push(num(a, end)?);
    }
    call(a, c"slice", &args)
}
pub(super) fn join<'a>(a: L<'a>, separator: &str) -> Result<L<'a>> {
    call(a, c"join", &[text(a, separator)?])
}
pub(super) fn cat<'a>(p: L<'a>, pieces: &[L<'a>]) -> Result<L<'a>> {
    let mut out = text(p, "")?;
    for piece in pieces {
        out = call(out, c"concat", &[*piece])?;
    }
    Ok(out)
}
pub(super) fn regex<'a>(p: L<'a>, pattern: &str, flags: &str) -> Result<L<'a>> {
    p.global()?
        .get(c"RegExp")?
        .construct(&[text(p, pattern)?, text(p, flags)?])
}
pub(super) fn matches(v: L<'_>, pattern: &str) -> Result<bool> {
    call(regex(v, pattern, "")?, c"test", &[v])?.truthy()
}
pub(super) fn replace<'a>(
    v: L<'a>,
    pattern: &str,
    flags: &str,
    replacement: &str,
) -> Result<L<'a>> {
    call(
        v,
        c"replace",
        &[regex(v, pattern, flags)?, text(v, replacement)?],
    )
}
pub(super) fn integer(v: L<'_>) -> Result<bool> {
    call(v.global()?.get(c"Number")?, c"isInteger", &[v])?.truthy()
}
pub(super) fn finite(v: L<'_>) -> Result<bool> {
    call(v.global()?.get(c"Number")?, c"isFinite", &[v])?.truthy()
}
pub(super) fn safe_integer(v: L<'_>) -> Result<bool> {
    call(v.global()?.get(c"Number")?, c"isSafeInteger", &[v])?.truthy()
}
pub(super) fn date_now(p: L<'_>) -> Result<L<'_>> {
    call(p.global()?.get(c"Date")?, c"now", &[])
}
pub(super) fn iso(v: L<'_>) -> Result<L<'_>> {
    call(
        v.global()?.get(c"Date")?.construct(&[v])?,
        c"toISOString",
        &[],
    )
}
pub(super) fn stringify(v: L<'_>) -> Result<L<'_>> {
    json_call(v, c"stringify", v)
}
pub(super) fn parse(v: L<'_>) -> Result<L<'_>> {
    json_call(v, c"parse", v)
}
pub(super) fn contains<'a>(a: L<'a>, v: L<'a>) -> Result<bool> {
    call(a, c"includes", &[v])?.truthy()
}
pub(super) fn has<'a>(a: L<'a>, v: L<'a>) -> Result<bool> {
    call(a, c"has", &[v])?.truthy()
}
pub(super) fn get<'a>(a: L<'a>, v: L<'a>) -> Result<L<'a>> {
    call(a, c"get", &[v])
}
pub(super) fn put<'a>(a: L<'a>, k: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"set", &[k, v])?;
    Ok(())
}
pub(super) fn delete<'a>(a: L<'a>, k: L<'a>) -> Result<bool> {
    call(a, c"delete", &[k])?.truthy()
}
pub(super) fn clear(a: L<'_>) -> Result<()> {
    call(a, c"clear", &[])?;
    Ok(())
}
pub(super) fn size(a: L<'_>) -> Result<f64> {
    a.get(c"size")?.number()
}
pub(super) fn all(a: L<'_>) -> Result<L<'_>> {
    call(a.global()?.get(c"Promise")?, c"all", &[a])
}
pub(super) fn invoke<'a>(a: L<'a>, key: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    async_result(a, || call(a, key, args))
}
pub(super) fn caught_value(p: L<'_>, error: napi::Error) -> Result<L<'_>> {
    match p.exception_value()? {
        Some(v) => Ok(v),
        None => error_value(p, &error.reason),
    }
}
pub(super) fn log<'a>(logger: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<()> {
    logger.catch(|| call(logger, name, args))?;
    Ok(())
}
pub(super) fn default_function<'a>(_p: L<'a>, value: L<'a>, default: L<'a>) -> Result<L<'a>> {
    Ok(if callable(value)? { value } else { default })
}
pub(super) fn hash<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let h = call(
        root(p)?.get(c"crypto")?,
        c"createHash",
        &[text(p, "sha256")?],
    )?;
    call(call(h, c"update", &[value])?, c"digest", &[text(p, "hex")?])
}
pub(super) fn uuid(p: L<'_>) -> Result<L<'_>> {
    root(p)?.get(c"crypto")?.get(c"randomUUID")?.call_plain(&[])
}
pub(super) fn read_json<'a>(p: L<'a>, file: L<'a>) -> Result<L<'a>> {
    parse(call(
        root(p)?.get(c"fs")?,
        c"readFileSync",
        &[file, text(p, "utf8")?],
    )?)
}
pub(super) fn promise_after<'a>(p: L<'a>, ms: L<'a>) -> Result<L<'a>> {
    let state = fields(p, &[("ms", ms)])?;
    let executor = function(state, "", 2, 2, |state, a| {
        state
            .global()?
            .get(c"setTimeout")?
            .call_plain(&[a[0], state.get(c"ms")?])?;
        undef(state)
    })?;
    p.global()?.get(c"Promise")?.construct(&[executor])
}
pub(super) fn callable_default<'a>(v: L<'a>, default: L<'a>) -> Result<L<'a>> {
    default_function(v, v, default)
}
pub(super) fn add_number(v: L<'_>, n: f64) -> Result<L<'_>> {
    let mut primitive = v;
    if object(v)? || callable(v)? {
        let exotic = v.get_key(v.global()?.get(c"Symbol")?.get(c"toPrimitive")?)?;
        if !exotic.nullish()? {
            primitive = exotic.call(v, &[text(v, "default")?])?;
            if object(primitive)? || callable(primitive)? {
                return Err(v.type_error("Cannot convert object to primitive value"));
            }
        } else {
            let mut found = false;
            for key in [c"valueOf", c"toString"] {
                let method = v.get(key)?;
                if callable(method)? {
                    let result = method.call(v, &[])?;
                    if !object(result)? && !callable(result)? {
                        primitive = result;
                        found = true;
                        break;
                    }
                }
            }
            if !found {
                return Err(v.type_error("Cannot convert object to primitive value"));
            }
        }
    }
    if primitive.kind()? == sys::ValueType::napi_string {
        cat(v, &[primitive, num(v, n)?])
    } else {
        num(v, primitive.number()? + n)
    }
}
