//! Provider log grammar and sanitization retain ECMAScript regex/UTF-16 behavior.
use super::util::*;
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(
        p,
        &[
            ("sanitizeWithUrls", 1, 1, |p, a| sanitize(p, a[0])),
            ("extractErrorText", 1, 1, |_, a| extract(a[0])),
            ("parseResetDelayMs", 1, 1, |_, a| reset(a[0])),
            ("opencodeRateLimitInfoFromError", 1, 2, |p, a| {
                rate_limit(
                    p,
                    a[0],
                    if a[1].undefined()? {
                        date_now(p)?
                    } else {
                        a[1]
                    },
                )
            }),
        ],
    )
}
pub(super) fn sanitize<'a>(p: L<'a>, raw: L<'a>) -> Result<L<'a>> {
    let raw = trim(raw)?;
    if !raw.truthy()? {
        return text(p, "");
    }
    let urls = array(p)?;
    let masked = call(
        raw,
        c"replace",
        &[
            regex(p, r#"https?://[^\s"']+"#, "g")?,
            function(urls, "", 1, 1, |urls, a| {
                push(urls, a[0])?;
                cat(
                    urls,
                    &[
                        text(urls, "\0URL")?,
                        num(urls, length(urls)? as f64 - 1.)?,
                        text(urls, "\0")?,
                    ],
                )
            })?,
        ],
    )?;
    let clean = call(
        root(p)?.get(c"apiError")?,
        c"sanitizeMessage",
        &[masked, text(p, "")?],
    )?;
    let restored = call(
        clean,
        c"replace",
        &[
            regex(p, r"\u0000URL(\d+)\u0000", "g")?,
            function(urls, "", 2, 2, |urls, a| {
                or(urls.get_key(num(urls, a[1].number()?)?)?, text(urls, "")?)
            })?,
        ],
    )?;
    call(restored, c"trim", &[])
}
pub(super) fn capture<'a>(value: L<'a>, pattern: &str) -> Result<L<'a>> {
    let m = call(regex(value, pattern, "")?, c"exec", &[value])?;
    if m.truthy()? {
        or(m.element(1)?, text(value, "")?)
    } else {
        text(value, "")
    }
}
pub(super) fn extract(line: L<'_>) -> Result<L<'_>> {
    let quoted = call(
        regex(line, r#" error\.error="((?:[^"\\]|\\.)*)""#, "")?,
        c"exec",
        &[line],
    )?;
    if quoted.truthy()? {
        return replace(quoted.element(1)?, r"\\(.)", "g", "$1");
    }
    capture(line, r" error\.error=(\S+)")
}
fn reset(value: L<'_>) -> Result<L<'_>> {
    let raw = str0(value)?;
    let m = call(
        regex(raw, r"resets?\s+in\s+([^.;\n]+)", "i")?,
        c"exec",
        &[raw],
    )?;
    if !m.truthy()? {
        return null(raw);
    }
    let parts = list(call(
        m.element(1)?,
        c"matchAll",
        &[regex(
            raw,
            r"(\d+(?:\.\d+)?)\s*(d|day|days|h|hr|hrs|hour|hours|m|min|mins|minute|minutes)\b",
            "ig",
        )?],
    )?)?;
    let mut total = 0.;
    for i in 0..length(parts)? {
        let part = parts.element(i)?;
        let n = part.element(1)?.number()?;
        if !n.is_finite() || n < 0. {
            continue;
        }
        let unit = s(call(part.element(2)?, c"toLowerCase", &[])?)?;
        total += n * if unit == "d" || unit.starts_with("day") {
            86400000.
        } else if unit == "h" || unit.starts_with("hr") || unit.starts_with("hour") {
            3600000.
        } else {
            60000.
        };
    }
    if total > 0. {
        call(raw.global()?.get(c"Math")?, c"round", &[num(raw, total)?])
    } else {
        null(raw)
    }
}
pub(super) fn rate_limit<'a>(p: L<'a>, message: L<'a>, at: L<'a>) -> Result<L<'a>> {
    let value = str0(message)?;
    let kind = if call(
        regex(p, r"\bweekly\s+usage\s+limit\s+reached\b", "i")?,
        c"test",
        &[value],
    )?
    .truthy()?
    {
        "weekly"
    } else if call(
        regex(
            p,
            r"\b(?:5\s*h(?:our)?|five[-\s]?hour|rolling)\s+usage\s+limit\s+reached\b",
            "i",
        )?,
        c"test",
        &[value],
    )?
    .truthy()?
    {
        "five_hour"
    } else {
        return null(p);
    };
    let delay = reset(value)?;
    freeze(fields(
        p,
        &[
            ("rateLimitType", text(p, kind)?),
            ("status", text(p, "rejected")?),
            ("utilization", num(p, 1.)?),
            (
                "resetsAt",
                if delay.nullish()? {
                    null(p)?
                } else {
                    call(
                        p.global()?.get(c"Math")?,
                        c"trunc",
                        &[num(p, (at.number()? + delay.number()?) / 1000.)?],
                    )?
                },
            ),
            ("provider", text(p, "opencode")?),
        ],
    )?)
}
fn line(value: L<'_>) -> Result<L<'_>> {
    if !value.truthy()? || call(value, c"indexOf", &[text(value, "timestamp=")?])?.number()? != 0. {
        return null(value);
    }
    let ts = call(
        value.global()?.get(c"Date")?,
        c"parse",
        &[capture(value, r"^timestamp=(\S+)")?],
    )?;
    fields(
        value,
        &[
            ("timestamp", if finite(ts)? { ts } else { num(value, 0.)? }),
            ("level", capture(value, r"level=(\S+)")?),
            ("run", capture(value, r" run=(\S+)")?),
            ("sessionId", capture(value, r" session\.id=(\S+)")?),
            (
                "directory",
                replace(
                    capture(value, r#" directory=("[^"]*"|\S+)"#)?,
                    r#"^"|"$"#,
                    "g",
                    "",
                )?,
            ),
            (
                "message",
                replace(
                    capture(value, r#" message=("[^"]*"|\S+)"#)?,
                    r#"^"|"$"#,
                    "g",
                    "",
                )?,
            ),
            ("line", value),
        ],
    )
}
pub(super) fn correlated<'a>(p: L<'a>, tail: L<'a>) -> Result<L<'a>> {
    let lines = call(tail, c"split", &[text(p, "\n")?])?;
    let runs = set(p)?;
    let mut best = null(p)?;
    for i in 0..length(lines)? {
        let raw = lines.element(i)?;
        let e = line(raw)?;
        if !e.truthy()?
            || e.get(c"timestamp")?.number()? < p.get(c"since")?.number()? - 5000.
            || e.get(c"timestamp")?.number()? > p.get(c"at")?.number()? + 5000.
        {
            continue;
        }
        if !eq(e.get(c"level")?, "ERROR")? {
            if !p.get(c"nativeId")?.truthy()?
                && p.get(c"cwd")?.truthy()?
                && e.get(c"directory")?.equals(p.get(c"cwd")?)?
                && e.get(c"timestamp")?.number()? >= p.get(c"since")?.number()? - 10000.
                && (eq(e.get(c"message")?, "creating instance")?
                    || eq(e.get(c"message")?, "fromDirectory")?)
                && e.get(c"run")?.truthy()?
            {
                call(runs, c"add", &[e.get(c"run")?])?;
            }
            continue;
        }
        let value = or(extract(raw)?, e.get(c"message")?)?;
        if !value.truthy()? {
            continue;
        }
        let matched = if p.get(c"nativeId")?.truthy()? {
            e.get(c"sessionId")?.equals(p.get(c"nativeId")?)?
        } else {
            e.get(c"run")?.truthy()? && has(runs, e.get(c"run")?)?
        };
        if matched
            && (!best.truthy()?
                || e.get(c"timestamp")?.number()? >= best.get(c"timestamp")?.number()?)
        {
            best = fields(
                p,
                &[
                    ("timestamp", e.get(c"timestamp")?),
                    ("text", value),
                    ("run", e.get(c"run")?),
                    ("sessionId", e.get(c"sessionId")?),
                ],
            )?;
        }
    }
    Ok(best)
}
