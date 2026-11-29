//! Business push orchestration. Only acknowledged, complete deliveries become receipts.
use super::{business_receipts as receipts, business_request as request, errors, util::*};

pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(
        p,
        &[
            ("createBusinessPushService", 0, 1, |p, a| {
                create(p, default_object(a[0])?)
            }),
            ("validateBusinessPushRequest", 1, 1, |p, a| {
                request::validate(p, a[0])
            }),
            ("browserPayloadOf", 1, 1, |_, a| request::payload(a[0])),
            ("normalizeDeliveryStats", 1, 1, |_, a| request::stats(a[0])),
        ],
    )?;
    out.set(c"ALLOWED_FIELDS", root(p)?.get(c"businessAllowedFields")?)?;
    out.set(c"ALLOWED_TYPES", root(p)?.get(c"businessAllowedTypes")?)?;
    out.set(
        c"BusinessPushRequestError",
        root(p)?.get(c"errors")?.get(c"BusinessPushRequestError")?,
    )?;
    out.set(c"DEFAULT_MAX_RECEIPTS", num(p, request::MAX_RECEIPTS)?)?;
    out.set(c"DEFAULT_RECEIPT_TTL_MS", num(p, request::TTL)?)?;
    Ok(out)
}
pub(super) fn create<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !callable(options.get(c"sendPushToAll")?)? {
        return Err(p.type_error("business push requires sendPushToAll"));
    }
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("sendPushToAll", options.get(c"sendPushToAll")?),
            (
                "receiptsFile",
                or(options.get(c"receiptsFile")?, text(p, "")?)?,
            ),
            (
                "now",
                or(options.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?,
            ),
            (
                "logger",
                or(options.get(c"logger")?, p.global()?.get(c"console")?)?,
            ),
            (
                "writeJson",
                or(options.get(c"writeJson")?, root(p)?.get(c"writeJson")?)?,
            ),
            (
                "ttlMs",
                coalesce(options.get(c"ttlMs")?, num(p, request::TTL)?)?,
            ),
            (
                "maxReceipts",
                coalesce(options.get(c"maxReceipts")?, num(p, request::MAX_RECEIPTS)?)?,
            ),
            ("receipts", map(p)?),
            ("inFlight", map(p)?),
        ],
    )?;
    let ttl = state.get(c"ttlMs")?;
    let max = state.get(c"maxReceipts")?;
    if !finite(ttl)? || ttl.number()? <= 0. {
        return Err(p.type_error("business push ttlMs must be positive"));
    }
    if !safe_integer(max)? || max.number()? <= 0. {
        return Err(p.type_error("business push maxReceipts must be a positive integer"));
    }
    receipts::load(state)?;
    methods(
        state,
        &[("notify", 1, |p, a| async_result(p, || notify(p, a[0])))],
    )?
    .freeze()
}
fn notify<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let req = request::validate(p, input)?;
    receipts::prune(p)?;
    let payload = request::payload(req)?;
    let key = hash(p, req.get(c"dedupeKey")?)?;
    let hash = hash(p, stringify(payload)?)?;
    let completed = get(p.get(c"receipts")?, key)?;
    if completed.truthy()? {
        check_hash(p, completed, hash)?;
        return receipts::duplicate(p, completed);
    }
    let context = fields(p, &[("state", p), ("key", key), ("payloadHash", hash)])?;
    let pending = get(p.get(c"inFlight")?, key)?;
    if pending.truthy()? {
        check_hash(p, pending, hash)?;
        return then(pending.get(c"promise")?, context, |c, a| {
            let p = c.get(c"state")?;
            let result = a[0];
            if result.get(c"body")?.get(c"delivered")?.truthy()? {
                let receipt = get(p.get(c"receipts")?, c.get(c"key")?)?;
                if receipt.truthy()? {
                    return receipts::duplicate(p, receipt);
                }
            }
            copy(
                result,
                &[(
                    "body",
                    copy(result.get(c"body")?, &[("deduped", flag(p, true)?)])?,
                )],
            )
        });
    }
    // Catch covers transport plus result normalization only, matching the original try/await.
    let transport = async_result(p, || p.get(c"sendPushToAll")?.call_plain(&[payload]))?;
    let normalized = then(transport, context, |c, a| {
        fields(c, &[("stats", request::stats(a[0])?)])
    })?;
    let recovered = recover(normalized, context, |c, a| {
        let p = c.get(c"state")?;
        receipts::warn(p, "business notification transport failed", a[0])?;
        fields(
            p,
            &[(
                "errorResult",
                request::error_result(p, 502., "PUSH_DELIVERY_ERROR", null(p)?, obj(p)?)?,
            )],
        )
    })?;
    let promise = then(recovered, context, finish_delivery)?;
    put(
        p.get(c"inFlight")?,
        key,
        fields(p, &[("payloadHash", hash), ("promise", promise)])?,
    )?;
    context.set(c"promise", promise)?;
    call(
        promise,
        c"finally",
        &[function(context, "", 0, 0, |c, _| {
            let pending = c.get(c"state")?.get(c"inFlight")?;
            let item = get(pending, c.get(c"key")?)?;
            if !item.nullish()? && item.get(c"promise")?.equals(c.get(c"promise")?)? {
                delete(pending, c.get(c"key")?)?;
            }
            undef(c)
        })?],
    )
}
fn check_hash<'a>(p: L<'a>, receipt: L<'a>, hash: L<'a>) -> Result<()> {
    if !receipt.get(c"payloadHash")?.equals(hash)? {
        return Err(errors::business(
            p,
            "IDEMPOTENCY_KEY_REUSE",
            Some("dedupeKey"),
        )?);
    }
    Ok(())
}
fn finish_delivery<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = c.get(c"state")?;
    let result = a[0];
    if result.get(c"errorResult")?.truthy()? {
        return result.get(c"errorResult");
    }
    let stats = result.get(c"stats")?;
    if !stats.truthy()? {
        return request::error_result(p, 502., "INVALID_DELIVERY_RESULT", null(p)?, obj(p)?);
    }
    if stats.get(c"subscriberCount")?.is_number(0.)? {
        return request::error_result(p, 503., "NO_PUSH_SUBSCRIBERS", stats, obj(p)?);
    }
    if !stats.get(c"failureCount")?.is_number(0.)?
        || !stats
            .get(c"deliveryCount")?
            .equals(stats.get(c"subscriberCount")?)?
    {
        return request::error_result(
            p,
            502.,
            "PUSH_DELIVERY_INCOMPLETE",
            stats,
            fields(
                p,
                &[(
                    "partial",
                    flag(p, stats.get(c"deliveryCount")?.number()? > 0.)?,
                )],
            )?,
        );
    }
    let receipt = fields(
        p,
        &[
            ("payloadHash", c.get(c"payloadHash")?),
            ("deliveredAt", now(p)?),
            ("stats", stats),
            ("persisted", flag(p, false)?),
        ],
    )?;
    put(p.get(c"receipts")?, c.get(c"key")?, receipt)?;
    receipts::prune(p)?;
    let persisted = match receipts::persist(p) {
        Ok(v) => v,
        Err(e) => {
            receipts::warn(
                p,
                "failed to persist notification receipt",
                caught_value(p, e)?,
            )?;
            false
        }
    };
    receipts::success(p, receipt, false, persisted)
}
