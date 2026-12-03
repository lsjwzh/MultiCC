//! Abstract relational comparison for live injected numeric limits.
use super::*;
use std::cmp::Ordering;
fn primitive(v: L<'_>) -> Result<L<'_>> {
    if object(v)? || callable(v)? {
        v.number_hint_primitive()
    } else {
        Ok(v)
    }
}
fn decimal_cmp(left: &str, right: &str) -> Ordering {
    let ln = left.starts_with('-');
    let rn = right.starts_with('-');
    if ln != rn {
        return if ln {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let l = left.trim_start_matches('-');
    let r = right.trim_start_matches('-');
    let result = l.len().cmp(&r.len()).then_with(|| l.cmp(r));
    if ln {
        result.reverse()
    } else {
        result
    }
}
fn big_number(big: L<'_>, number: f64) -> Result<Option<Ordering>> {
    if number.is_nan() {
        return Ok(None);
    }
    if number == f64::INFINITY {
        return Ok(Some(Ordering::Less));
    }
    if number == f64::NEG_INFINITY {
        return Ok(Some(Ordering::Greater));
    }
    let truncated = big
        .global()?
        .get(c"BigInt")?
        .call_plain(&[num(big, number.trunc())?])?;
    let result = decimal_cmp(&s(big)?, &s(truncated)?);
    Ok(Some(if result == Ordering::Equal {
        if number.fract() > 0. {
            Ordering::Less
        } else if number.fract() < 0. {
            Ordering::Greater
        } else {
            result
        }
    } else {
        result
    }))
}
pub(super) fn compare<'a>(left: L<'a>, right: L<'a>) -> Result<Option<Ordering>> {
    let left = primitive(left)?;
    let right = primitive(right)?;
    let lk = left.kind()?;
    let rk = right.kind()?;
    if lk == sys::ValueType::napi_string && rk == sys::ValueType::napi_string {
        return Ok(Some(multicc_core::js::compare_units(
            &left.coerce_string()?,
            &right.coerce_string()?,
        )));
    }
    let big = sys::ValueType::napi_bigint;
    let string = sys::ValueType::napi_string;
    if lk == big && rk == string {
        let Some(right) = right.catch(|| right.global()?.get(c"BigInt")?.call_plain(&[right]))?
        else {
            return Ok(None);
        };
        return Ok(Some(decimal_cmp(&s(left)?, &s(right)?)));
    }
    if lk == string && rk == big {
        let Some(left) = left.catch(|| left.global()?.get(c"BigInt")?.call_plain(&[left]))? else {
            return Ok(None);
        };
        return Ok(Some(decimal_cmp(&s(left)?, &s(right)?)));
    }
    if lk == big && rk == big {
        return Ok(Some(decimal_cmp(&s(left)?, &s(right)?)));
    }
    if lk == big {
        return big_number(left, right.number()?);
    }
    if rk == big {
        return Ok(big_number(right, left.number()?)?.map(Ordering::reverse));
    }
    Ok(left.number()?.partial_cmp(&right.number()?))
}
pub(crate) fn ge<'a>(l: L<'a>, r: L<'a>) -> Result<bool> {
    Ok(matches!(
        compare(l, r)?,
        Some(Ordering::Greater | Ordering::Equal)
    ))
}
pub(crate) fn gt<'a>(l: L<'a>, r: L<'a>) -> Result<bool> {
    Ok(compare(l, r)? == Some(Ordering::Greater))
}
pub(crate) fn le<'a>(l: L<'a>, r: L<'a>) -> Result<bool> {
    Ok(matches!(
        compare(l, r)?,
        Some(Ordering::Less | Ordering::Equal)
    ))
}
pub(crate) fn lt<'a>(l: L<'a>, r: L<'a>) -> Result<bool> {
    Ok(compare(l, r)? == Some(Ordering::Less))
}
