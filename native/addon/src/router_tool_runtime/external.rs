use super::*;
const WAIT_ID: &str = "^wait-router-[a-f0-9]{24}$";

fn seconds<'a>(
    p: L<'a>,
    value: L<'a>,
    name: &str,
    min: f64,
    default: Option<f64>,
) -> Result<L<'a>> {
    if value.nullish()? || value.is_string("")? {
        return match default {
            Some(n) => num(p, n),
            None => invalid(p, &format!("{name} is required")),
        };
    }
    let n = value.explicit_number()?;
    if !(min..=604800.).contains(&n) {
        return invalid(p, &format!("{name} must be between {min} and 604800"));
    }
    num(p, n)
}
fn missing<T>(j: L<'_>) -> Result<T> {
    fail(
        rt(j)?,
        "external_wait_not_found",
        &format!(
            "external wait {} was not found for this session",
            s(j.get(c"waitId")?)?
        ),
        404,
    )
}
fn owned<'a>(j: L<'a>, w: L<'a>) -> Result<L<'a>> {
    if !w.truthy()?
        || !w.get(c"sessionId")?.equals(caller(j)?)?
        || !matches(string_or_empty(w.get(c"id")?)?, WAIT_ID)?
        || !w
            .get(c"metadata")?
            .optional(c"source")?
            .is_string("router-mcp")?
    {
        return missing(j);
    }
    Ok(w)
}
fn summary(w: L<'_>) -> Result<L<'_>> {
    let m = w.get(c"metadata")?;
    fields(
        w,
        &[
            ("wait_id", w.get(c"id")?),
            ("mode", w.get(c"mode")?),
            ("status", w.get(c"status")?),
            (
                "reason",
                string(coalesce(
                    m.optional(c"reason")?,
                    coalesce(w.get(c"reason")?, text(w, "")?)?,
                )?)?,
            ),
            (
                "due_at",
                coalesce(m.optional(c"dueAt")?, coalesce(w.get(c"dueAt")?, null(w)?)?)?,
            ),
            ("created_at", coalesce(w.get(c"createdAt")?, null(w)?)?),
            ("resolved_at", coalesce(w.get(c"resolvedAt")?, null(w)?)?),
            ("cancelled_at", coalesce(w.get(c"cancelledAt")?, null(w)?)?),
        ],
    )
}
pub(super) fn register(j: L<'_>) -> Result<L<'_>> {
    allowed(
        j,
        &[
            "mode",
            "reason",
            "timeout_seconds",
            "delay_seconds",
            "idempotency_key",
        ],
    )?;
    let a = args(j)?;
    let mode = string_or_empty(a.get(c"mode")?)?;
    let p = rt(j)?;
    if !mode.is_string("callback")? && !mode.is_string("delay")? {
        return invalid(p, "mode must be callback or delay");
    }
    let reason = clean(p, a.get(c"reason")?, "reason", 4096)?;
    let explicit = trimmed(a.get(c"idempotency_key")?)?;
    let explicit = if explicit.truthy()? {
        id(p, explicit, "idempotency_key")?
    } else {
        null(p)?
    };
    let (timeout, delay) = if mode.is_string("callback")? {
        if !a.get(c"delay_seconds")?.nullish()? {
            return invalid(p, "delay_seconds is valid only for delay mode");
        }
        (
            seconds(
                p,
                a.get(c"timeout_seconds")?,
                "timeout_seconds",
                10.,
                Some(1800.),
            )?,
            null(p)?,
        )
    } else {
        if !a.get(c"timeout_seconds")?.nullish()? {
            return invalid(p, "timeout_seconds is valid only for callback mode");
        }
        (
            null(p)?,
            seconds(p, a.get(c"delay_seconds")?, "delay_seconds", 1., None)?,
        )
    };
    let fingerprint = stable(p, &[mode, reason, timeout, delay])?;
    let prefix = text(j, "external-wait")?;
    let sid = caller(j)?;
    let suffix = if explicit.truthy()? {
        stable(p, &[prefix, sid, explicit])?
    } else {
        stable(
            p,
            &[prefix, sid, ctx(j)?.get(c"turnId")?, mode, fingerprint],
        )?
    };
    let wait = cat(j, &[text(j, "wait-router-")?, suffix])?;
    let spec = fields(
        j,
        &[
            ("id", wait),
            ("session", sid),
            ("mode", mode),
            ("reason", reason),
            ("source", text(j, "router-mcp")?),
            ("registrationFingerprint", fingerprint),
        ],
    )?;
    for key in [c"taskId", c"originDispatchId"] {
        let v = ctx(j)?.get(key)?;
        if v.truthy()? {
            spec.set(key, v)?;
        }
    }
    if mode.is_string("callback")? {
        spec.set(c"timeoutSec", timeout)?;
    } else {
        spec.set(c"delaySec", delay)?;
    }
    j.set(c"spec", spec)?;
    j.set(c"waitId", wait)?;
    then(port(j, c"getExternalWait", &[wait])?, j, |j, a| {
        if a[0].truthy()? {
            return duplicate(j, a);
        }
        then(port(j, c"listExternalWaits", &[caller(j)?])?, j, |j, a| {
            let mut count = 0;
            if a[0].is_array()? {
                a[0].for_each(|w| {
                    if s(string_or_empty(w.optional(c"id")?)?)?.starts_with("wait-router-") {
                        count += 1;
                    }
                    Ok(())
                })?;
            }
            if count >= 8 {
                return fail(
                    rt(j)?,
                    "external_wait_limit",
                    "a session cannot have more than 8 pending external waits",
                    409,
                );
            }
            let pending = async_result(j, || port(j, c"registerExternalWait", &[j.get(c"spec")?]))?;
            call(
                pending,
                c"then",
                &[
                    function(j, "registered", 1, 1, registered)?,
                    function(j, "registrationFailed", 1, 1, |j, a| {
                        if !a[0].optional(c"code")?.is_string("WAIT_ALREADY_EXISTS")? {
                            return Err(a[0].throw_error());
                        }
                        then(
                            port(j, c"getExternalWait", &[j.get(c"waitId")?])?,
                            j,
                            duplicate,
                        )
                    })?,
                ],
            )
        })
    })
}
fn duplicate<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let w = owned(j, a[0])?;
    let spec = j.get(c"spec")?;
    let mode = spec.get(c"mode")?;
    let existing = w.get(c"metadata")?.optional(c"registrationFingerprint")?;
    if !w.get(c"mode")?.equals(mode)?
        || existing.truthy()? && !existing.equals(spec.get(c"registrationFingerprint")?)?
    {
        return fail(
            rt(j)?,
            "idempotency_conflict",
            "idempotency_key is already bound to a different wait",
            409,
        );
    }
    let out = summary(w)?;
    let instruction = if mode.is_string("callback")? {
        out.set(c"callback_url", null(j)?)?;
        out.set(c"callback_url_unavailable", flag(j, true)?)?;
        "This is an at-most-once replay. The callback capability is not rotated or re-exposed."
            .into()
    } else if w.get(c"status")?.is_string("pending")? {
        "The existing durable delay remains scheduled.".into()
    } else {
        format!(
            "The existing durable delay is already {}; no new wait was created.",
            s(w.get(c"status")?)?
        )
    };
    copy(
        out,
        &[
            ("ok", flag(j, true)?),
            ("duplicate", flag(j, true)?),
            ("instruction", text(j, &instruction)?),
        ],
    )
}
fn registered<'a>(j: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let w = a[0];
    let out = summary(w)?;
    let msg = if j.get(c"spec")?.get(c"mode")?.is_string("callback")? {
        let url = w.get(c"callbackUrl")?;
        let url = if url.truthy()? {
            string(url)?
        } else {
            let base = ctx(j)?.get(c"baseUrl")?;
            let token = w.get(c"token")?;
            if !base.truthy()? || !token.truthy()? {
                let cancel =
                    async_result(j, || port(j, c"cancelExternalWait", &[j.get(c"waitId")?]))?;
                return then(recover(cancel, j, noop)?, j, |j, _| {
                    fail(
                        rt(j)?,
                        "callback_url_unavailable",
                        "callback URL could not be created for this process capability",
                        503,
                    )
                });
            }
            cat(
                j,
                &[
                    base,
                    path_id(j, "/api/wait/", w.get(c"id")?, "/resolve?token=")?,
                    path_id(j, "", token, "")?,
                ],
            )?
        };
        out.set(c"callback_url", url)?;
        out.set(c"callback_url_unavailable", flag(j, false)?)?;
        "Give this capability URL only to the external producer. End the turn after any remaining work; MultiCC will resume this session when the callback arrives."
    } else {
        out.set(c"due_at", coalesce(w.get(c"dueAt")?, out.get(c"due_at")?)?)?;
        "The wake-up is durable. End the turn after any remaining work; MultiCC will resume this session when the delay expires."
    };
    copy(
        out,
        &[
            ("ok", flag(j, true)?),
            ("duplicate", flag(j, false)?),
            ("instruction", text(j, msg)?),
        ],
    )
}
pub(super) fn inspect(j: L<'_>) -> Result<L<'_>> {
    allowed(j, &["wait_id"])?;
    let wait = id(rt(j)?, args(j)?.get(c"wait_id")?, "wait_id")?;
    j.set(c"waitId", wait)?;
    if !matches(wait, WAIT_ID)? {
        return missing(j);
    }
    then(port(j, c"getExternalWait", &[wait])?, j, |j, a| {
        let w = owned(j, a[0])?;
        if j.get(c"tool")?.is_string("get_external_wait")? {
            return copy(summary(w)?, &[("ok", flag(j, true)?)]);
        }
        j.set(c"wait", w)?;
        then(
            port(j, c"cancelExternalWait", &[w.get(c"id")?])?,
            j,
            |j, a| {
                let r = a[0];
                if !r.optional(c"ok")?.is_true()? {
                    let status = r.optional(c"status")?;
                    let code = s(fallback(
                        r.optional(c"code")?,
                        "external_wait_cancel_rejected".into(),
                    )?)?;
                    let msg = if status.truthy()? {
                        format!("external wait is {}", s(status)?)
                    } else {
                        "external wait could not be cancelled".into()
                    };
                    return fail(
                        rt(j)?,
                        &code,
                        &msg,
                        if code == "not_found" { 404 } else { 409 },
                    );
                }
                j.set(c"duplicate", flag(j, r.get(c"idempotent")?.is_true()?)?)?;
                then(
                    port(j, c"getExternalWait", &[j.get(c"wait")?.get(c"id")?])?,
                    j,
                    |j, a| {
                        let w = j.get(c"wait")?;
                        let out = if a[0].truthy()? {
                            summary(a[0])?
                        } else {
                            fields(
                                j,
                                &[
                                    ("wait_id", w.get(c"id")?),
                                    ("mode", w.get(c"mode")?),
                                    ("status", text(j, "cancelled")?),
                                ],
                            )?
                        };
                        copy(
                            out,
                            &[("ok", flag(j, true)?), ("duplicate", j.get(c"duplicate")?)],
                        )
                    },
                )
            },
        )
    })
}
