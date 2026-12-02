use super::*;
fn source(v: L<'_>) -> Result<L<'_>> {
    string(coalesce(v, text(v, "")?)?)
}
fn exec<'a>(pattern: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(pattern, c"exec", &[value])
}
pub(super) fn steps<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let input = source(input)?;
    let plan = exec(regex(p, &format!("^{PLAN} (.+)$"), "m")?, input)?;
    let ids = if plan.truthy()? {
        let ids = array(p)?;
        call(
            call(plan.element(1)?, c"trim", &[])?,
            c"split",
            &[regex(p, r"\s+", "")?],
        )?
        .for_each(|id| {
            if length(ids)? < 12 && matches(id, "^[a-z][a-z0-9-]*$")? {
                push(ids, id)?;
            }
            Ok(())
        })?;
        ids
    } else {
        p.get(c"steps")?
    };
    let by_id = map(p)?;
    ids.for_each(|id| {
        put(
            by_id,
            id,
            fields(
                p,
                &[
                    ("id", id),
                    ("state", text(p, "pending")?),
                    ("startedAt", null(p)?),
                    ("endedAt", null(p)?),
                    ("note", null(p)?),
                    ("progress", null(p)?),
                ],
            )?,
        )
    })?;
    let pattern = regex(
        p,
        &format!(r"^{STEP} (\S+) (start|done|skip|progress) (\d+)(?: (.*))?$"),
        "gm",
    )?;
    loop {
        let found = exec(pattern, input)?;
        if !found.truthy()? {
            break;
        }
        let step = get(by_id, found.element(1)?)?;
        let action = found.element(2)?;
        let note = found.element(4)?;
        if step.truthy()? && eq(action, "progress")? {
            if eq(step.get(c"state")?, "running")? && note.truthy()? {
                let percent = exec(regex(p, r"(\d{1,3})%", "")?, note)?;
                let value = if percent.truthy()? {
                    num(p, percent.element(1)?.explicit_number()?.min(100.))?
                } else {
                    null(p)?
                };
                step.set(
                    c"progress",
                    fields(
                        p,
                        &[
                            ("text", slice(call(note, c"trim", &[])?, 0., Some(80.))?),
                            ("percent", value),
                        ],
                    )?,
                )?;
            }
        } else if step.truthy()? {
            let at = iso(num(p, found.element(3)?.explicit_number()? * 1000.)?)?;
            if eq(action, "start")? {
                step.set(c"state", text(p, "running")?)?;
                step.set(c"startedAt", at)?;
            } else {
                step.set(
                    c"state",
                    text(
                        p,
                        if eq(action, "done")? {
                            "done"
                        } else {
                            "skipped"
                        },
                    )?,
                )?;
                step.set(c"endedAt", at)?;
                if !step.get(c"startedAt")?.truthy()? {
                    step.set(c"startedAt", at)?;
                }
            }
            if !eq(action, "start")? {
                step.set(c"progress", null(p)?)?;
            }
            if note.truthy()? {
                step.set(c"note", slice(call(note, c"trim", &[])?, 0., Some(80.))?)?;
            }
        }
    }
    list(call(by_id, c"values", &[])?)
}
pub(super) fn parse_log<'a>(p: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let input = source(input)?;
    let found = exec(
        regex(
            p,
            &format!(r"{START} (\S+) force=(\d)(?: target=(\S*))?"),
            "",
        )?,
        input,
    )?;
    let mut at = null(p)?;
    let mut force = flag(p, false)?;
    let mut target = null(p)?;
    if found.truthy()? {
        at = found.element(1)?;
        force = flag(p, eq(found.element(2)?, "1")?)?;
        target = or(found.element(3)?, null(p)?)?;
    }
    let mut exit = null(p)?;
    let pattern = regex(p, &format!(r"{EXIT} (\d+)"), "g")?;
    loop {
        let found = exec(pattern, input)?;
        if !found.truthy()? {
            break;
        }
        exit = num(p, found.element(1)?.explicit_number()?)?;
    }
    let parsed_steps = steps(p, input)?;
    let tail = replace(input, &format!(r"^{START}.*\n?"), "m", "")?;
    let tail = replace(tail, &format!(r"{EXIT} \d+\n?"), "g", "")?;
    let tail = replace(tail, &format!(r"^(?:{STEP}|{PLAN}) .*\n?"), "gm", "")?;
    let frames = array(p)?;
    call(string(tail)?, c"split", &[text(p, "\n")?])?.for_each(|line| {
        let mut last = text(p, "")?;
        call(line, c"split", &[text(p, "\r")?])?.for_each(|frame| {
            if call(frame, c"trim", &[])?.truthy()? {
                last = frame;
            }
            Ok(())
        })?;
        push(frames, last)
    })?;
    let tail = call(join(frames, "\n")?, c"trim", &[])?;
    fields(
        p,
        &[
            ("startedAt", at),
            ("force", force),
            ("targetVersion", target),
            ("exitCode", exit),
            ("steps", parsed_steps),
            ("tail", tail),
        ],
    )
}
pub(super) fn status<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = with_default(options, obj(p)?)?;
    let root = options.get(c"rootDir")?;
    let env = with_default(options.get(c"env")?, p.get(c"process")?.get(c"env")?)?;
    let fs = with_default(options.get(c"fsImpl")?, p.get(c"fs")?)?;
    let path = with_default(options.get(c"pathImpl")?, p.get(c"path")?)?;
    let clock = with_default(options.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let bytes = with_default(options.get(c"tailBytes")?, num(p, 8192.)?)?;
    let stale_after = with_default(options.get(c"staleAfterMs")?, num(p, 900000.)?)?;
    if !root.truthy()? {
        return Err(p.type_error("update status requires rootDir"));
    }
    let file = log_path(
        p,
        fields(
            p,
            &[
                ("rootDir", root),
                ("env", env),
                ("fsImpl", fs),
                ("pathImpl", path),
            ],
        )?,
    )?;
    let stat = p.catch(|| call(fs, c"statSync", &[file]))?;
    let Some(stat) = stat else {
        return fields(
            p,
            &[
                ("state", text(p, "idle")?),
                ("running", flag(p, false)?),
                ("exitCode", null(p)?),
                ("startedAt", null(p)?),
                ("updatedAt", null(p)?),
                ("force", flag(p, false)?),
                ("steps", array(p)?),
                ("tail", text(p, "")?),
                ("logPath", file),
            ],
        );
    };
    let mut content = text(p, "")?;
    let mut parsed_steps = array(p)?;
    if p.catch(|| {
        let text = call(
            call(fs, c"readFileSync", &[file])?,
            c"toString",
            &[text(p, "utf8")?],
        )?;
        content = if length(text)? as f64 > bytes.explicit_number()? * 4. {
            slice(text, -bytes.explicit_number()? * 4., None)?
        } else {
            text
        };
        parsed_steps = steps(p, text)?;
        undef(p)
    })?
    .is_none()
    {
        content = text(p, "")?;
    }
    let parsed = copy(parse_log(p, content)?, &[("steps", parsed_steps)])?;
    let updated = iso(or(
        stat.get(c"mtimeMs")?,
        or(stat.get(c"mtime")?, num(p, 0.)?)?,
    )?)?;
    let tail = parsed.get(c"tail")?;
    let tail = if length(tail)? as f64 > bytes.explicit_number()? {
        slice(tail, -bytes.explicit_number()?, None)?
    } else {
        tail
    };
    let exit = parsed.get(c"exitCode")?;
    let out = fields(
        p,
        &[
            (
                "state",
                if !exit.nullish()? {
                    text(
                        p,
                        if exit.equals(num(p, 0.)?)? {
                            "succeeded"
                        } else {
                            "failed"
                        },
                    )?
                } else {
                    undef(p)?
                },
            ),
            ("running", flag(p, false)?),
            ("exitCode", exit),
            ("startedAt", parsed.get(c"startedAt")?),
            ("updatedAt", updated),
            ("force", parsed.get(c"force")?),
            ("targetVersion", parsed.get(c"targetVersion")?),
            ("steps", parsed_steps),
        ],
    )?;
    if exit.nullish()? {
        let silent = call(
            p.global()?.get(c"Math")?,
            c"max",
            &[
                num(p, 0.)?,
                num(
                    p,
                    clock.call_plain(&[])?.explicit_number()?
                        - or(stat.get(c"mtimeMs")?, num(p, 0.)?)?.explicit_number()?,
                )?,
            ],
        )?;
        let stale = silent.number()? > stale_after.explicit_number()?;
        out.set(c"state", text(p, if stale { "stale" } else { "running" })?)?;
        out.set(c"running", flag(p, !stale)?)?;
        out.set(c"silentMs", silent)?;
    }
    out.set(c"tail", tail)?;
    out.set(c"logPath", file)?;
    Ok(out)
}
