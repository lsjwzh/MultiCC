//! Successful delivery receipts survive persistence failure without resending.
use super::{business_request as request, util::*};
pub(super) fn warn<'a>(p: L<'a>, label: &str, error: L<'a>) -> Result<()> {
    let message = if error.truthy()? {
        error.get(c"message")?
    } else {
        error
    };
    let safe = root(p)?
        .get(c"publicSafety")?
        .get(c"sanitizePublicText")?
        .call_plain(&[message, text(p, label)?])?;
    p.catch(|| {
        call(
            p.get(c"logger")?,
            c"warn",
            &[cat(
                p,
                &[
                    text(p, "[multicc/push] ")?,
                    text(p, label)?,
                    text(p, ": ")?,
                    safe,
                ],
            )?],
        )
    })?;
    Ok(())
}
pub(super) fn prune(p: L<'_>) -> Result<()> {
    prune_at(p, now(p)?)
}
fn prune_at<'a>(p: L<'a>, timestamp: L<'a>) -> Result<()> {
    let receipts = p.get(c"receipts")?;
    receipts.for_each(|entry| {
        let key = entry.element(0)?;
        let receipt = entry.element(1)?;
        if !finite(receipt.get(c"deliveredAt")?)?
            || receipt.get(c"deliveredAt")?.number()? > add_number(timestamp, 300000.)?.number()?
            || timestamp.number()? - receipt.get(c"deliveredAt")?.number()?
                > p.get(c"ttlMs")?.number()?
        {
            delete(receipts, key)?;
        }
        Ok(())
    })?;
    let maximum = p.get(c"maxReceipts")?.number()?;
    if size(receipts)? <= maximum {
        return Ok(());
    }
    let ordered = list(call(receipts, c"entries", &[])?)?;
    call(
        ordered,
        c"sort",
        &[function(p, "", 2, 2, |p, a| {
            num(
                p,
                a[0].element(1)?.get(c"deliveredAt")?.number()?
                    - a[1].element(1)?.get(c"deliveredAt")?.number()?,
            )
        })?],
    )?;
    let oldest = slice(ordered, 0., Some(size(receipts)? - maximum))?;
    for i in 0..length(oldest)? {
        delete(receipts, oldest.element(i)?.element(0)?)?;
    }
    Ok(())
}
pub(super) fn load(p: L<'_>) -> Result<()> {
    let file = p.get(c"receiptsFile")?;
    if !file.truthy()? || !call(root(p)?.get(c"fs")?, c"existsSync", &[file])?.truthy()? {
        return Ok(());
    }
    let loaded = (|| {
        let doc = read_json(p, file)?;
        if !doc.truthy()?
            || !doc.get(c"version")?.is_number(1.)?
            || !doc.get(c"receipts")?.truthy()?
            || doc.get(c"receipts")?.kind()? != sys::ValueType::napi_object
            || doc.get(c"receipts")?.is_array()?
        {
            return Err(error_value(p, "invalid receipt document")?.throw_error());
        }
        let values = entries(doc.get(c"receipts")?)?;
        for i in 0..length(values)? {
            let row = values.element(i)?;
            let key = row.element(0)?;
            let value = row.element(1)?;
            let stats = request::stats(if value.truthy()? {
                value.get(c"stats")?
            } else {
                value
            })?;
            if !matches(key, r"^[a-f0-9]{64}$")?
                || !value.truthy()?
                || !matches(
                    or(value.get(c"payloadHash")?, text(p, "")?)?,
                    r"^[a-f0-9]{64}$",
                )?
                || !finite(value.get(c"deliveredAt")?)?
                || !stats.truthy()?
                || stats.get(c"subscriberCount")?.is_number(0.)?
                || !stats.get(c"failureCount")?.is_number(0.)?
                || !stats
                    .get(c"deliveryCount")?
                    .equals(stats.get(c"subscriberCount")?)?
            {
                continue;
            }
            put(
                p.get(c"receipts")?,
                key,
                fields(
                    p,
                    &[
                        ("payloadHash", value.get(c"payloadHash")?),
                        ("deliveredAt", value.get(c"deliveredAt")?),
                        ("stats", stats),
                        ("persisted", flag(p, true)?),
                    ],
                )?,
            )?;
        }
        prune(p)
    })();
    if let Err(error) = loaded {
        warn(
            p,
            "ignored invalid notification receipt store",
            caught_value(p, error)?,
        )?;
        clear(p.get(c"receipts")?)?;
    }
    Ok(())
}
pub(super) fn persist(p: L<'_>) -> Result<bool> {
    if !p.get(c"receiptsFile")?.truthy()? {
        return Ok(false);
    }
    prune(p)?;
    let stored = obj(p)?;
    p.get(c"receipts")?.for_each(|entry| {
        let key = entry.element(0)?;
        let receipt = entry.element(1)?;
        stored.set_key(
            key,
            fields(
                p,
                &[
                    ("payloadHash", receipt.get(c"payloadHash")?),
                    ("deliveredAt", receipt.get(c"deliveredAt")?),
                    ("stats", receipt.get(c"stats")?),
                ],
            )?,
        )
    })?;
    p.get(c"writeJson")?.call_plain(&[
        p.get(c"receiptsFile")?,
        fields(p, &[("version", num(p, 1.)?), ("receipts", stored)])?,
    ])?;
    call(p.get(c"receipts")?, c"values", &[])?
        .for_each(|receipt| receipt.set(c"persisted", flag(p, true)?))?;
    Ok(true)
}
pub(super) fn duplicate<'a>(p: L<'a>, receipt: L<'a>) -> Result<L<'a>> {
    let mut persisted = receipt.get(c"persisted")?.is_true()?;
    if !persisted {
        match persist(p) {
            Ok(value) => persisted = value,
            Err(error) => warn(
                p,
                "failed to persist notification receipt",
                caught_value(p, error)?,
            )?,
        }
    }
    success(p, receipt, true, persisted)
}
pub(super) fn success<'a>(
    p: L<'a>,
    receipt: L<'a>,
    deduped: bool,
    persisted: bool,
) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("statusCode", num(p, 200.)?),
            (
                "body",
                merged(
                    p,
                    &[
                        fields(
                            p,
                            &[
                                ("ok", flag(p, true)?),
                                ("delivered", flag(p, true)?),
                                ("deduped", flag(p, deduped)?),
                                ("dedupe_persisted", flag(p, persisted)?),
                            ],
                        )?,
                        request::public_stats(receipt.get(c"stats")?)?,
                    ],
                )?,
            ),
        ],
    )
}
