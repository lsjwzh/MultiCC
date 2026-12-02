use super::*;
fn re_exec<'a>(v: L<'a>, pattern: &str, flags: &str) -> Result<L<'a>> {
    call(regex(v, pattern, flags)?, c"exec", &[v])
}
pub(super) fn window<'a>(label: L<'a>, claude: bool) -> Result<L<'a>> {
    let patterns = if claude {
        [r"session|hour|5\s*h", r"week|7\s*day", r"month|30\s*day"]
    } else {
        [r"5\s*小时|小时用量", r"7\s*天|天用量|周", r"总|月"]
    };
    for (pattern, token) in patterns.into_iter().zip(["5h", "1wk", "1m"]) {
        if re_exec(empty(label)?, pattern, if claude { "i" } else { "" })?.truthy()? {
            return text(label, token);
        }
    }
    null(label)
}
pub(super) fn reset<'a>(v: L<'a>, at: L<'a>, claude: bool) -> Result<L<'a>> {
    let date = v.global()?.get(c"Date")?;
    let v = empty(v)?;
    if !claude {
        let m = re_exec(
            v,
            r"(\d{4}-)?(\d{1,2})-(\d{1,2})(?:\s+(\d{1,2}):(\d{2}))?\s*后重置",
            "",
        )?;
        if !m.truthy()? {
            return null(v);
        }
        let year = m.element(1)?;
        let current = date.construct(&[at])?;
        let y = if year.truthy()? {
            slice(year, 0., Some(4.))?.number()?
        } else {
            call(current, c"getFullYear", &[])?.number()?
        };
        let args = [
            num(v, y)?,
            num(v, m.element(2)?.number()? - 1.)?,
            num(v, m.element(3)?.number()?)?,
            num(v, or(m.element(4)?, num(v, 0.)?)?.number()?)?,
            num(v, or(m.element(5)?, num(v, 0.)?)?.number()?)?,
        ];
        let stamp = call(date.construct(&args)?, c"getTime", &[])?;
        if !year.truthy()? && stamp.number()? < at.number()? - 86400000. {
            let mut args = args;
            args[0] = num(v, y + 1.)?;
            return call(date.construct(&args)?, c"getTime", &[]);
        }
        return Ok(stamp);
    }
    let relative = re_exec(v, r"resets?\s+in\s+(.+)", "i")?;
    if relative.truthy()? {
        let re = regex(
            v,
            r"(\d+)\s*(days?|d|hrs?|hours?|h|mins?|minutes?|m)\b",
            "gi",
        )?;
        let mut seconds = 0.;
        let mut found = false;
        loop {
            let m = call(re, c"exec", &[relative.element(1)?])?;
            if !m.truthy()? {
                break;
            }
            found = true;
            let unit = strv(lower(m.element(2)?)?)?;
            seconds += m.element(1)?.number()?
                * if unit.starts_with('d') {
                    86400.
                } else if unit.starts_with('h') {
                    3600.
                } else {
                    60.
                };
        }
        if found {
            return num(v, at.number()? + seconds * 1000.);
        }
    }
    let m = re_exec(
        v,
        r"resets?\s+(?:on\s+)?(sun|mon|tue|wed|thu|fri|sat)[a-z]*\.?(?:\s+at)?(?:\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)?)?",
        "i",
    )?;
    if !m.truthy()? {
        return null(v);
    }
    let mut hour = or(m.element(2)?, num(v, 0.)?)?.number()?;
    let minute = or(m.element(3)?, num(v, 0.)?)?.number()?;
    let meridiem = strv(lower(empty(m.element(4)?)?)?)?;
    if meridiem == "pm" && hour < 12. {
        hour += 12.
    }
    if meridiem == "am" && hour == 12. {
        hour = 0.
    }
    if hour > 23. || minute > 59. {
        return null(v);
    }
    let d = date.construct(&[at])?;
    call(
        d,
        c"setHours",
        &[num(v, hour)?, num(v, minute)?, num(v, 0.)?, num(v, 0.)?],
    )?;
    let day = strv(lower(m.element(1)?)?)?;
    let weekday = ["sun", "mon", "tue", "wed", "thu", "fri", "sat"]
        .iter()
        .position(|x| *x == day)
        .unwrap_or(0) as f64;
    let old = call(d, c"getDate", &[])?.number()?;
    let day = call(d, c"getDay", &[])?.number()?;
    call(d, c"setDate", &[num(v, old + (weekday - day + 7.) % 7.)?])?;
    if call(d, c"getTime", &[])?.number()? <= at.number()? {
        let old = call(d, c"getDate", &[])?.number()?;
        call(d, c"setDate", &[num(v, old + 7.)?])?;
    }
    call(d, c"getTime", &[])
}
pub(super) fn ready<'a>(v: L<'a>, kind: &str) -> Result<L<'a>> {
    let t = empty(v)?;
    let pattern = match kind {
        "claude" => {
            r"current session|weekly|monthly|5\s*hour|7\s*day|30\s*day|resets?\s+in|会话|周用量|月用量|5 小时"
        }
        "aliyun" => r"用量|额度|剩余|配额|已使用",
        _ => r"用量进度|总使用量|小时用量|7\s*天用量|周用量|月用量",
    };
    flag(
        v,
        re_exec(t, r"\d+(?:\.\d+)?\s*%", "")?.truthy()?
            && re_exec(t, pattern, if kind == "claude" { "i" } else { "" })?.truthy()?,
    )
}
pub(super) fn summary<'a>(v: L<'a>, at: L<'a>, kind: &str) -> Result<L<'a>> {
    let raw = call(empty(v)?, c"split", &[regex(v, r"\n+", "")?])?;
    let lines = array(v)?;
    raw.for_each(|l| {
        let t = trim(l)?;
        if t.truthy()? {
            push(lines, t)?
        }
        Ok(())
    })?;
    let hits = array(v)?;
    let claude = kind == "claude";
    let plan = match kind {
        "claude" => r"^(max|pro|team|enterprise|standard|plus|opus|sonnet|haiku|free)$",
        "aliyun" => r"^(coding|standard|pro|free|体验|正式|旗舰)$",
        _ => r"^(code|plus|pro|premium|standard|free|免费|会员|高级会员)$",
    };
    let boiler = match kind {
        "claude" => r"resets?\b|重置|remaining",
        "aliyun" => r"后重置|重置时间|刷新|到期|续费",
        _ => r"后重置|重置时间|刷新",
    };
    let mut section = null(v)?;
    for i in 0..length(lines)? {
        let line = lines.element(i)?;
        let m = re_exec(line, r"(\d+(?:\.\d+)?)\s*%", "")?;
        if !m.truthy()? {
            if claude {
                section = or(window(line, true)?, section)?;
            }
            continue;
        }
        let mut label = text(v, "")?;
        for step in 1..=6 {
            if i < step {
                break;
            }
            let cand = lines.element(i - step)?;
            if matches(cand, "%")? {
                break;
            }
            if re_exec(cand, plan, "i")?.truthy()?
                || re_exec(cand, boiler, if claude { "i" } else { "" })?.truthy()?
            {
                continue;
            }
            label = slice(cand, 0., Some(24.))?;
            break;
        }
        let mut stamp = null(v)?;
        for direction in if claude { vec![1i32, -1] } else { vec![1] } {
            for step in 1..=3 {
                let j = i as i32 + direction * step;
                if j < 0 || j >= length(lines)? as i32 {
                    break;
                }
                let cand = lines.element(j as u32)?;
                if matches(cand, "%")? {
                    break;
                }
                if claude && re_exec(cand, plan, "i")?.truthy()? {
                    continue;
                }
                let candidate = reset(cand, at, claude)?;
                if candidate.truthy()? {
                    stamp = candidate;
                    break;
                }
                if claude {
                    break;
                }
                if re_exec(
                    cand,
                    if kind == "aliyun" {
                        r"后重置|重置时间"
                    } else {
                        r"后重置"
                    },
                    "",
                )?
                .truthy()?
                {
                    break;
                }
            }
            if stamp.truthy()? {
                break;
            }
        }
        let token = or(window(label, claude)?, section)?;
        let n = num(v, m.element(1)?.number()?)?;
        push(
            hits,
            fields(
                v,
                &[
                    ("window", token),
                    ("label", label),
                    ("usedPercent", n),
                    ("percent", n),
                    ("resetMs", stamp),
                    ("line", slice(line, 0., Some(80.))?),
                ],
            )?,
        )?;
        if length(hits)? >= if kind == "aliyun" { 6 } else { 4 } {
            break;
        }
    }
    if length(hits)? > 0 {
        Ok(hits)
    } else {
        null(v)
    }
}
pub(super) fn oauth(v: L<'_>) -> Result<L<'_>> {
    if !v.truthy()? || !object(v)? {
        return null(v);
    }
    let limits = v.get(c"limits")?;
    let by = obj(v)?;
    if limits.is_array()? {
        limits.for_each(|l| {
            let kind = l.optional(c"kind")?;
            let key = if kind.is_string("session")? {
                Some(c"five_hour")
            } else if kind.is_string("weekly_all")? {
                Some(c"seven_day")
            } else {
                None
            };
            if let Some(key) = key {
                let percent = l.get(c"percent")?;
                if !percent.nullish()? && percent.explicit_number()?.is_finite() {
                    by.set(key, l)?
                }
            }
            Ok(())
        })?;
    }
    let out = array(v)?;
    for (key, token, label) in [
        (c"five_hour", "5h", "Current session"),
        (c"seven_day", "1wk", "All models"),
        (c"seven_day_opus", "1wk", "Opus"),
        (c"seven_day_sonnet", "1wk", "Sonnet"),
    ] {
        let w = v.get(key)?;
        let l = by.get(key)?;
        if !l.truthy()? && (!w.truthy()? || !object(w)?) {
            continue;
        }
        let raw = if l.truthy()? {
            l.get(c"percent")?
        } else {
            w.get(c"utilization")?
        };
        if !l.truthy()? && raw.nullish()? {
            continue;
        }
        let n = raw.explicit_number()?;
        if !n.is_finite() {
            continue;
        }
        let percent = num(v, (n.clamp(0., 100.) * 10.).round() / 10.)?;
        let reset = or(
            l.optional(c"resets_at")?,
            or(w.optional(c"resets_at")?, null(v)?)?,
        )?;
        let stamp = if reset.truthy()? {
            finite_number(call(
                v.global()?.get(c"Date")?,
                c"parse",
                &[string(reset)?],
            )?)?
        } else {
            null(v)?
        };
        let name = if l.truthy()? {
            strv(l.get(c"kind")?)?
        } else {
            key.to_string_lossy().into_owned()
        };
        push(
            out,
            fields(
                v,
                &[
                    ("window", text(v, token)?),
                    ("label", text(v, label)?),
                    ("usedPercent", percent),
                    ("percent", percent),
                    ("resetMs", stamp),
                    ("line", text(v, &format!("{name}: {}", strv(num(v, n)?)?))?),
                ],
            )?,
        )?;
    }
    if length(out)? > 0 {
        Ok(out)
    } else {
        null(v)
    }
}
pub(super) fn opencode(v: L<'_>) -> Result<L<'_>> {
    if !v.truthy()? || v.kind()? != sys::ValueType::napi_string {
        return null(v);
    }
    let out = obj(v)?;
    let mut found = false;
    for (key, name) in [
        ("rollingUsage", "rolling"),
        ("weeklyUsage", "weekly"),
        ("monthlyUsage", "monthly"),
    ] {
        let pattern = format!(
            r#"{key}\s*:\s*(?:\$R\[\d+\]\s*=\s*)?\{{\s*status\s*:\s*["']([a-z][a-z-]*)["']\s*,\s*resetInSec\s*:\s*(\d+)\s*,\s*usagePercent\s*:\s*(\d+)\s*\}}"#
        );
        let m = re_exec(v, &pattern, "")?;
        let value = if m.truthy()? {
            found = true;
            fields(
                v,
                &[
                    ("status", m.element(1)?),
                    ("resetInSec", num(v, m.element(2)?.number()?)?),
                    ("usagePercent", num(v, m.element(3)?.number()?)?),
                ],
            )?
        } else {
            null(v)?
        };
        out.set_key(text(v, name)?, value)?;
    }
    if !found {
        return null(v);
    }
    let m = re_exec(v, r"useBalance\s*:\s*(!0|!1|true|false)", "")?;
    out.set(
        c"useBalance",
        if m.truthy()? {
            let x = strv(m.element(1)?)?;
            flag(v, x == "!0" || x == "true")?
        } else {
            null(v)?
        },
    )?;
    Ok(out)
}
