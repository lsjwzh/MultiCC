//! Compare only sanitized projections. Preserve JavaScript key sorting and UTF-16 string semantics.
use super::*;
const SENSITIVE: &str =
    r"(?:^|[_-])(auth|authorization|token|secret|password|credential|cookie|api[_-]?key)(?:$|[_-])";
fn sensitive(key: L<'_>) -> Result<bool> {
    call(regex(key, SENSITIVE, "i")?, c"test", &[key])?.truthy()
}
fn collect<'a>(value: L<'a>, found: L<'a>, seen: L<'a>) -> Result<()> {
    if !object(value)? || has(seen, value)? {
        return Ok(());
    }
    call(seen, c"add", &[value])?;
    let pairs = entries(value)?;
    for i in 0..length(pairs)? {
        let pair = pairs.element(i)?;
        let child = pair.element(1)?;
        if sensitive(pair.element(0)?)?
            && matches!(
                child.kind()?,
                sys::ValueType::napi_string | sys::ValueType::napi_number
            )
        {
            let str = string(child)?;
            if str.truthy()? {
                call(found, c"add", &[str])?;
            }
        } else if object(child)? {
            collect(child, found, seen)?;
        }
    }
    Ok(())
}
pub(super) fn secrets<'a>(v: L<'a>, found: L<'a>) -> Result<()> {
    collect(v, found, set(v)?)
}
fn marker<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    let hash = hash(p, string(value)?)?;
    cat(
        p,
        &[
            text(p, "[REDACTED:")?,
            slice(hash, 0., Some(12.))?,
            text(p, "]")?,
        ],
    )
}
pub(super) fn scrub<'a>(p: L<'a>, value: L<'a>, secrets: L<'a>) -> Result<L<'a>> {
    let mut result = replace(
        string(value)?,
        r#"Bearer\s+[^\s"']+"#,
        "gi",
        "Bearer [REDACTED]",
    )?;
    result = replace(
        result,
        r"([?&](?:token|access[_-]?token|key|api[_-]?key|auth|secret|password|credential)=)[^&#\s]+",
        "gi",
        "$1[REDACTED]",
    )?;
    result = replace(result, r"//[^/@\s]+:[^/@\s]+@", "g", "//[REDACTED]@")?;
    secrets.for_each(|secret| {
        if secret.truthy()? && !(secret.get(c"length")?.number()? < 4.) {
            result = call(
                call(result, c"split", &[secret])?,
                c"join",
                &[marker(p, secret)?],
            )?;
        }
        Ok(())
    })?;
    Ok(result)
}
pub(super) fn redact<'a>(p: L<'a>, v: L<'a>, known: L<'a>) -> Result<L<'a>> {
    let found = if known.truthy()? {
        known
    } else {
        let found = set(p)?;
        secrets(v, found)?;
        found
    };
    visit(p, v, text(p, "")?, found, set(p)?)
}
fn visit<'a>(p: L<'a>, v: L<'a>, key: L<'a>, known: L<'a>, seen: L<'a>) -> Result<L<'a>> {
    match v.kind()? {
        sys::ValueType::napi_null
        | sys::ValueType::napi_undefined
        | sys::ValueType::napi_number
        | sys::ValueType::napi_boolean => return Ok(v),
        sys::ValueType::napi_string => {
            return if sensitive(key)? {
                marker(p, v)
            } else {
                scrub(p, v, known)
            }
        }
        sys::ValueType::napi_function => return text(p, "[function]"),
        sys::ValueType::napi_object => {}
        _ => return string(v),
    }
    if has(seen, v)? {
        return text(p, "[circular]");
    }
    call(seen, c"add", &[v])?;
    if v.is_array()? {
        let state = fields(p, &[("ports", root(p)?), ("seen", seen), ("known", known)])?;
        return call(
            v,
            c"map",
            &[function(state, "", 1, 1, |s, a| {
                visit(s, a[0], text(s, "")?, s.get(c"known")?, s.get(c"seen")?)
            })?],
        );
    }
    let out = obj(p)?;
    let keys = call(keys(v)?, c"sort", &[])?;
    for i in 0..length(keys)? {
        let k = keys.element(i)?;
        out.set_key(k, visit(p, v.get_key(k)?, k, known, seen)?)?;
    }
    Ok(out)
}
pub(super) fn diff<'a>(
    p: L<'a>,
    left: L<'a>,
    right: L<'a>,
    prefix: L<'a>,
    out: L<'a>,
) -> Result<L<'a>> {
    if length(out)? >= 100 || stringify(left)?.equals(stringify(right)?)? {
        return Ok(out);
    }
    if !object(left)? || !object(right)? || left.is_array()? != right.is_array()? {
        push(
            out,
            fields(p, &[("path", prefix), ("legacy", left), ("cpr", right)])?,
        )?;
    } else if left.is_array()? {
        for i in 0..length(left)?.max(length(right)?) {
            if length(out)? >= 100 {
                break;
            }
            diff(
                p,
                left.element(i)?,
                right.element(i)?,
                cat(p, &[prefix, text(p, &format!("[{i}]"))?])?,
                out,
            )?;
        }
    } else {
        let all = call(keys(left)?, c"concat", &[keys(right)?])?;
        let unique = p.global()?.get(c"Set")?.construct(&[all])?;
        let sorted = call(list(unique)?, c"sort", &[])?;
        for i in 0..length(sorted)? {
            if length(out)? >= 100 {
                break;
            }
            let k = sorted.element(i)?;
            diff(
                p,
                left.get_key(k)?,
                right.get_key(k)?,
                cat(p, &[prefix, text(p, ".")?, k])?,
                out,
            )?;
        }
    }
    Ok(out)
}
