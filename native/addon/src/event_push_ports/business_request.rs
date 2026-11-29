//! Business notification schema and public delivery statistics.
use super::{errors, util::*};
pub(super) const TTL: f64 = 30. * 24. * 60. * 60. * 1000.;
pub(super) const MAX_RECEIPTS: f64 = 4096.;
pub(super) const STAT_NAMES: [&str; 5] = [
    "subscriberCount",
    "deliveryCount",
    "failureCount",
    "staleCount",
    "remainingSubscriberCount",
];
pub(super) fn init(p: L<'_>) -> Result<()> {
    root(p)?.set(
        c"businessAllowedFields",
        p.global()?.get(c"Set")?.construct(&[strings(
            p,
            &["title", "body", "type", "tag", "url", "dedupeKey"],
        )?])?,
    )?;
    root(p)?.set(
        c"businessAllowedTypes",
        p.global()?
            .get(c"Set")?
            .construct(&[strings(p, &["strategy-actionable", "strategy-test"])?])?,
    )
}
fn required<'a>(p: L<'a>, input: L<'a>, field: &str, limit: u32, body: bool) -> Result<L<'a>> {
    let value = input.get_key(text(p, field)?)?;
    if value.kind()? != sys::ValueType::napi_string {
        return Err(errors::business(p, "INVALID_FIELD_TYPE", Some(field))?);
    }
    if !value.equals(call(value, c"trim", &[])?)? || length(value)? == 0 {
        return Err(errors::business(p, "INVALID_FIELD_VALUE", Some(field))?);
    }
    if length(list(value)?)? > limit {
        return Err(errors::business(p, "FIELD_TOO_LONG", Some(field))?);
    }
    let pattern = if body {
        r"[\u0000-\u0008\u000b\u000c\u000d\u000e-\u001f\u007f-\u009f]"
    } else {
        r"[\u0000-\u001f\u007f-\u009f]"
    };
    if call(regex(p, pattern, "u")?, c"test", &[value])?.truthy()? {
        return Err(errors::business(
            p,
            "INVALID_CONTROL_CHARACTER",
            Some(field),
        )?);
    }
    Ok(value)
}
pub(super) fn validate<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let object = p.global()?.get(c"Object")?;
    if !input.truthy()?
        || input.kind()? != sys::ValueType::napi_object
        || input.is_array()?
        || (!call(object, c"getPrototypeOf", &[input])?.equals(object.get(c"prototype")?)?
            && call(object, c"getPrototypeOf", &[input])?.kind()? != sys::ValueType::napi_null)
    {
        return Err(errors::business(p, "INVALID_REQUEST_BODY", None)?);
    }
    let allowed = root(p)?.get(c"businessAllowedFields")?;
    let names = keys(input)?;
    for i in 0..length(names)? {
        let field = names.element(i)?;
        if !has(allowed, field)? {
            return Err(errors::failure(
                p,
                "BusinessPushRequestError",
                &[text(p, "UNKNOWN_FIELD")?, field],
            )?);
        }
    }
    allowed.for_each(|field| {
        let own = object.get(c"prototype")?.get(c"hasOwnProperty")?;
        if !call(own, c"call", &[input, field])?.truthy()? {
            return Err(errors::failure(
                p,
                "BusinessPushRequestError",
                &[text(p, "MISSING_FIELD")?, field],
            )?);
        }
        Ok(())
    })?;
    let title = required(p, input, "title", 80, false)?;
    let body = required(p, input, "body", 2000, true)?;
    let kind = required(p, input, "type", 64, false)?;
    let tag = required(p, input, "tag", 128, false)?;
    let url = required(p, input, "url", 64, false)?;
    let key = required(p, input, "dedupeKey", 256, false)?;
    if !has(root(p)?.get(c"businessAllowedTypes")?, kind)? {
        return Err(errors::business(
            p,
            "UNSUPPORTED_NOTIFICATION_TYPE",
            Some("type"),
        )?);
    }
    if !matches(tag, r"^[A-Za-z0-9._:-]+$")? {
        return Err(errors::business(p, "INVALID_FIELD_VALUE", Some("tag"))?);
    }
    if !eq(url, "/manage")? {
        return Err(errors::business(p, "UNSAFE_NOTIFICATION_URL", Some("url"))?);
    }
    if !matches(key, r"^[A-Za-z0-9._:+|-]+$")? {
        return Err(errors::business(
            p,
            "INVALID_FIELD_VALUE",
            Some("dedupeKey"),
        )?);
    }
    fields(
        p,
        &[
            ("title", title),
            ("body", body),
            ("type", kind),
            ("tag", tag),
            ("url", url),
            ("dedupeKey", key),
        ],
    )?
    .freeze()
}
pub(super) fn payload(request: L<'_>) -> Result<L<'_>> {
    fields(
        request,
        &[
            ("title", request.get(c"title")?),
            ("body", request.get(c"body")?),
            ("type", request.get(c"type")?),
            ("tag", request.get(c"tag")?),
            ("url", request.get(c"url")?),
        ],
    )?
    .freeze()
}
pub(super) fn stats(v: L<'_>) -> Result<L<'_>> {
    if !v.truthy()? || v.kind()? != sys::ValueType::napi_object {
        return null(v);
    }
    let stats = obj(v)?;
    for name in STAT_NAMES {
        let key = text(v, name)?;
        if !safe_integer(v.get_key(key)?)? || v.get_key(key)?.number()? < 0. {
            return null(v);
        }
        stats.set_key(key, v.get_key(key)?)?;
    }
    if stats.get(c"deliveryCount")?.number()? + stats.get(c"failureCount")?.number()?
        != stats.get(c"subscriberCount")?.number()?
        || stats.get(c"staleCount")?.number()? > stats.get(c"failureCount")?.number()?
        || stats.get(c"remainingSubscriberCount")?.number()?
            > stats.get(c"subscriberCount")?.number()?
    {
        return null(v);
    }
    Ok(stats)
}
pub(super) fn public_stats(v: L<'_>) -> Result<L<'_>> {
    fields(
        v,
        &[
            ("subscriber_count", v.get(c"subscriberCount")?),
            ("delivery_count", v.get(c"deliveryCount")?),
            ("failure_count", v.get(c"failureCount")?),
            ("stale_count", v.get(c"staleCount")?),
            (
                "remaining_subscriber_count",
                v.get(c"remainingSubscriberCount")?,
            ),
        ],
    )
}
pub(super) fn error_result<'a>(
    p: L<'a>,
    status: f64,
    error: &str,
    stats: L<'a>,
    extra: L<'a>,
) -> Result<L<'a>> {
    let fallback = obj(p)?;
    for key in STAT_NAMES {
        fallback.set_key(text(p, key)?, num(p, 0.)?)?;
    }
    let body = merged(
        p,
        &[
            fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("delivered", flag(p, false)?),
                    ("deduped", flag(p, false)?),
                ],
            )?,
            public_stats(or(stats, fallback)?)?,
            fields(p, &[("error", text(p, error)?)])?,
            extra,
        ],
    )?;
    fields(p, &[("statusCode", num(p, status)?), ("body", body)])
}
