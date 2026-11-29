//! Trigger validation and glob compilation, preserving order and code-unit matching.
use super::util::*;
pub(super) const PROMPT: &str = "【multicc 自动触发】请使用 multicc-trigger skill 执行检查流程：查看当前 git 改动（git status/diff），提醒我该提交或该补/跑测试的地方；简短汇报即可，不要擅自修改代码或提交。";
pub(super) fn types(p: L<'_>) -> Result<L<'_>> {
    freeze(strings(
        p,
        &["post-turn", "file-change", "schedule", "event"],
    )?)
}
fn clamp<'a>(v: L<'a>, min: f64, max: f64, fallback: f64) -> Result<L<'a>> {
    let n = v
        .global()?
        .get(c"parseInt")?
        .call_plain(&[v, num(v, 10.)?])?
        .number()?;
    num(
        v,
        if n.is_nan() {
            fallback
        } else {
            n.clamp(min, max)
        },
    )
}
pub(super) fn label(t: L<'_>) -> Result<L<'_>> {
    if eq(t.get(c"type")?, "file-change")? {
        return cat(
            t,
            &[
                text(t, "文件变更 ")?,
                join(or(t.get(c"paths")?, array(t)?)?, ",")?,
            ],
        );
    }
    if eq(t.get(c"type")?, "schedule")? {
        return cat(t, &[text(t, "定时 ")?, t.get(c"cron")?]);
    }
    if eq(t.get(c"type")?, "event")? {
        return cat(
            t,
            &[text(t, "事件 ")?, join(or(t.get(c"on")?, array(t)?)?, ",")?],
        );
    }
    text(t, "每轮结束")
}
pub(super) fn validate<'a>(p: L<'a>, b: L<'a>) -> Result<L<'a>> {
    let kind = str0(b.get(c"type")?)?;
    if !contains(p.get(c"types")?, kind)? {
        return fields(p, &[("error", text(p, "invalid type")?)]);
    }
    let d = p.get(c"deps")?;
    if eq(kind, "event")? {
        let rules = root(p)?.get(c"eventPolicy")?.get(c"rules")?;
        let result = call(
            rules,
            c"validateEventRule",
            &[
                b,
                fields(
                    p,
                    &[
                        (
                            "idFactory",
                            function(p, "", 0, 0, |p, _| {
                                call(p.get(c"deps")?.get(c"crypto")?, c"randomUUID", &[])
                            })?,
                        ),
                        ("nowIso", function(p, "", 0, 0, |p, _| iso(now(p)?))?),
                        ("scope", text(p, "session")?),
                    ],
                )?,
            ],
        )?;
        if result.get(c"error")?.truthy()? {
            return fields(p, &[("error", result.get(c"error")?)]);
        }
        let problem = call(
            rules,
            c"channelProblem",
            &[
                result.get(c"rule")?,
                or(
                    d.get(c"checkChannelTarget")?,
                    registry(p)?.get(c"checkTarget")?,
                )?,
            ],
        )?;
        return if problem.truthy()? {
            fields(p, &[("error", problem)])
        } else {
            fields(p, &[("trigger", result.get(c"rule")?)])
        };
    }
    let id = if b.get(c"id")?.truthy()? {
        b.get(c"id")?
    } else {
        call(d.get(c"crypto")?, c"randomUUID", &[])?
    };
    let prompt = if !b.get(c"prompt")?.nullish()? {
        slice(string(b.get(c"prompt")?)?, 0., Some(4000.))?
    } else {
        text(p, "")?
    };
    let cooldown = clamp(
        b.get(c"cooldownMs")?,
        0.,
        86400000.,
        if eq(kind, "post-turn")? { 30000. } else { 0. },
    )?;
    let created = if b.get(c"createdAt")?.truthy()? {
        b.get(c"createdAt")?
    } else {
        iso(now(p)?)?
    };
    let t = fields(
        p,
        &[
            ("id", id),
            ("type", kind),
            ("enabled", flag(p, !b.get(c"enabled")?.is_false()?)?),
            ("prompt", prompt),
            ("cooldownMs", cooldown),
            ("mode", text(p, "inject")?),
            ("createdAt", created),
        ],
    )?;
    if eq(kind, "file-change")? {
        let raw = b.get(c"paths")?;
        let paths = if raw.kind()? == sys::ValueType::napi_string {
            array_of(p, &[raw])?
        } else {
            raw
        };
        if !paths.is_array()? || length(paths)? == 0 {
            return fields(p, &[("error", text(p, "file-change requires paths[]")?)]);
        }
        // map(String) precedes slice, including conversion failures past the cap.
        t.set(
            c"paths",
            slice(
                call(paths, c"map", &[p.global()?.get(c"String")?])?,
                0.,
                Some(20.),
            )?,
        )?;
        t.set(
            c"debounceMs",
            clamp(b.get(c"debounceMs")?, 500., 60000., 3000.)?,
        )?;
    }
    if eq(kind, "schedule")? {
        if !b.get(c"cron")?.truthy()?
            || !call(d.get(c"cron")?, c"validate", &[string(b.get(c"cron")?)?])?.truthy()?
        {
            return fields(p, &[("error", text(p, "invalid cron expression")?)]);
        }
        t.set(c"cron", string(b.get(c"cron")?)?)?;
    }
    fields(p, &[("trigger", t)])
}
pub(super) fn glob(g: L<'_>) -> Result<L<'_>> {
    let mut expression = text(g, "")?;
    let mut i = 0;
    while (i as f64) < g.get(c"length")?.number()? {
        let c = g.get_key(num(g, i as f64)?)?;
        let part = if eq(c, "*")? {
            if eq(g.get_key(num(g, i as f64 + 1.)?)?, "*")? {
                i += 1;
                if eq(g.get_key(num(g, i as f64 + 1.)?)?, "/")? {
                    i += 1;
                }
                text(g, ".*")?
            } else {
                text(g, "[^/]*")?
            }
        } else if eq(c, "?")? {
            text(g, "[^/]")?
        } else if contains(text(g, ".+^${}()|[]\\")?, c)? {
            cat(g, &[text(g, "\\")?, c])?
        } else {
            c
        };
        expression = cat(g, &[expression, part])?;
        i += 1;
    }
    g.global()?
        .get(c"RegExp")?
        .construct(&[cat(g, &[text(g, "^")?, expression, text(g, "$")?])?])
}
pub(super) fn matches_glob<'a>(p: L<'a>, path: L<'a>, pattern: L<'a>) -> Result<L<'a>> {
    let cache = p.get(c"globCache")?;
    let mut re = get(cache, pattern)?;
    if !re.truthy()? {
        re = glob(pattern)?;
        put(cache, pattern, re)?;
    }
    call(re, c"test", &[path])
}
pub(super) fn any<'a>(p: L<'a>, path: L<'a>, globs: L<'a>) -> Result<bool> {
    if !globs.is_array()? {
        return Ok(false);
    }
    for i in 0..length(globs)? {
        if own(globs, num(p, i as f64)?)? && matches_glob(p, path, globs.element(i)?)?.truthy()? {
            return Ok(true);
        }
    }
    Ok(false)
}
