use super::*;

pub(super) const IDLE: f64 = 6. * 60. * 60. * 1000.;
pub(super) const INTERVAL: f64 = 15. * 60. * 1000.;
pub(super) const DELAY: f64 = 30_000.;
pub(super) const BATCH: f64 = 16.;
pub(super) const LIMIT: f64 = 16.;
pub(super) const STATES: &[&str] = &["planned", "awake", "hibernating", "hibernated", "thawing"];

pub(super) fn state(v: L<'_>) -> Result<String> {
    let field = v.optional(c"workspaceState")?;
    Ok(if let Some(s) = field.string()? {
        let s = s.to_string_lossy();
        if STATES.contains(&s.as_str()) {
            s
        } else {
            "awake".into()
        }
    } else {
        "awake".into()
    })
}
pub(super) fn millis(v: L<'_>) -> Result<Option<f64>> {
    if v.nullish()? || v.is_string("")? {
        return Ok(None);
    }
    let n = match v.number_value()? {
        Some(n) => n,
        None => call(v.global()?.get(c"Date")?.construct(&[v])?, c"getTime", &[])?.number()?,
    };
    Ok((n.is_finite() && n >= 0.).then_some(n))
}
pub(super) fn timestamp(v: L<'_>) -> Result<L<'_>> {
    match millis(v)? {
        Some(n) => iso(num(v, n)?),
        None => null(v),
    }
}
fn task_times(v: L<'_>, max: &mut f64) -> Result<()> {
    if !object(v)? {
        return Ok(());
    }
    entries(v)?.for_each(|pair| {
        let k = s(pair.element(0)?)?.to_ascii_lowercase();
        let child = pair.element(1)?;
        if k.ends_with("at") || k.ends_with("ts") {
            if let Some(n) = millis(child)? {
                *max = max.max(n)
            }
        } else if object(child)? {
            task_times(child, max)?
        }
        Ok(())
    })
}
pub(super) fn inferred<'a>(p: L<'a>, r: L<'a>, h: L<'a>) -> Result<L<'a>> {
    let mut latest = millis(r.get(c"createdAt")?)?.unwrap_or(0.);
    if h.is_array()? {
        h.for_each(|row| {
            if !row.truthy()?
                || yes(row, c"_interim")?
                || yes(row, c"interim")?
                || yes(row, c"partial")?
            {
                return Ok(());
            }
            let mut at = row.get(c"ts")?;
            if at.nullish()? {
                at = row.get(c"createdAt")?
            }
            if at.nullish()? {
                at = row.get(c"updatedAt")?
            }
            if let Some(n) = millis(at)? {
                latest = latest.max(n)
            }
            Ok(())
        })?
    }
    task_times(r.get(c"taskState")?, &mut latest)?;
    task_times(r.get(c"currentTask")?, &mut latest)?;
    timestamp(num(p, latest)?)
}
pub(super) fn triggers(r: L<'_>) -> Result<bool> {
    let arr = r.optional(c"triggers")?;
    if !arr.is_array()? {
        return Ok(false);
    }
    for i in 0..length(arr)? {
        if yes(arr.element(i)?, c"enabled")? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(super) fn running_task(r: L<'_>) -> Result<bool> {
    let t = r.optional(c"taskState")?;
    Ok(t.optional(c"runState")?.is_string("running")?
        || t.optional(c"queueState")?.is_string("running")?)
}
pub(super) fn git_busy(r: L<'_>) -> Result<bool> {
    Ok(yes(r, c"rebaseInProgress")?
        || yes(r.optional(c"conflicts")?, c"length")?
        || yes(r, c"mergeInProgress")?)
}
pub(super) fn eligibility<'a>(p: L<'a>, r: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let now_value = o.get(c"nowMs")?;
    let now = if now_value.undefined()? {
        date_now(p)?.number()?
    } else {
        now_value.explicit_number()?
    };
    let idle = with_default(o.get(c"idleMs")?, num(p, IDLE)?)?.explicit_number()?;
    let reasons = array(p)?;
    for (condition, reason) in [
        (!r.optional(c"kind")?.is_string("chat")?, "not_task_chat"),
        (!yes(r, c"taskBoundTaskId")?, "not_task_bound"),
        (
            yes(r, c"workspaceOwnerSessionId")?,
            "shared_shell_workspace",
        ),
        (yes(r, c"taskExecutionSlot")?, "task_execution_slot"),
        (yes(r, c"ephemeral")?, "ephemeral"),
        (
            yes(r, c"experimental")? || yes(r, c"experimentalMode")?,
            "experimental",
        ),
        (yes(r, c"loginFlow")?, "login_flow"),
    ] {
        if condition {
            push(reasons, text(p, reason)?)?
        }
    }
    let ty = r.optional(c"type")?;
    if let Some(t) = ty.string()? {
        let t = t.to_string_lossy();
        if ["commander", "gateway", "worker", "aux", "system"].contains(&t.as_str())
            && !contains(with_default(o.get(c"allowTypes")?, array(p)?)?, ty)?
        {
            push(reasons, text(p, &format!("type_{t}"))?)?
        }
    }
    if triggers(r)? {
        push(reasons, text(p, "enabled_trigger")?)?
    }
    let workspace = state(r)?;
    if workspace != "awake" {
        push(reasons, text(p, &format!("state_{workspace}"))?)?
    }
    if git_busy(r)? {
        push(reasons, text(p, "git_transition")?)?
    }
    if running_task(r)? {
        push(reasons, text(p, "running_task")?)?
    }
    let blockers = o.get(c"blockers")?;
    if blockers.is_array()? {
        blockers.for_each(|b| {
            let clean = slice(
                replace(string(fallback(b, "".into())?)?, "[^a-z0-9_.-]", "gi", "_")?,
                0.,
                Some(80.),
            )?;
            if clean.truthy()? {
                push(reasons, clean)?
            }
            Ok(())
        })?
    }
    let mut at = millis(r.optional(c"lastWorkAt")?)?;
    if at.is_none() {
        at = millis(r.optional(c"createdAt")?)?
    }
    let last = at.unwrap_or(now);
    if now - last < idle {
        push(reasons, text(p, "not_idle")?)?
    }
    fields(
        p,
        &[
            ("eligible", flag(p, length(reasons)? == 0)?),
            ("reasons", reasons.freeze()?),
            ("lastWorkMs", num(p, last)?),
        ],
    )?
    .freeze()
}
pub(super) fn safe_code<'a>(p: L<'a>, err: L<'a>, fallback: &str) -> Result<L<'a>> {
    let raw = s(or(err.optional(c"code")?, text(p, fallback)?)?)?;
    let code = match raw.as_str() {
        "WORKTREE_BRANCH_MISSING" => "hibernate_branch_missing",
        "WORKTREE_BRANCH_MISMATCH" => "hibernate_branch_mismatch",
        "WORKTREE_NOT_REGISTERED" => "hibernate_worktree_unregistered",
        "WORKTREE_PATH_MISSING" => "hibernate_path_missing",
        v if v.len() <= 80
            && v.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && v.bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c)) =>
        {
            v
        }
        _ => fallback,
    };
    text(p, code)
}
pub(super) fn degraded(observed: L<'_>) -> Result<Option<&'static str>> {
    if !yes(observed, c"pathExists")? {
        return Ok(None);
    }
    let code = observed.get(c"code")?;
    Ok(if code.is_string("WORKTREE_BRANCH_MISMATCH")? {
        Some("workspace_branch_mismatch")
    } else if code.is_string("WORKTREE_NOT_REGISTERED")? {
        Some("workspace_worktree_unregistered")
    } else {
        None
    })
}
pub(super) fn option_num(v: L<'_>, fallback: f64) -> Result<f64> {
    if v.nullish()? || v.is_string("")? {
        return Ok(fallback);
    }
    let n = v.explicit_number()?;
    Ok(if n.is_finite() { n } else { fallback })
}
pub(super) fn override_idle(p: L<'_>, o: L<'_>, ignore: bool) -> Result<f64> {
    if ignore {
        return Ok(0.);
    }
    let v = o.optional(c"idleMs")?;
    let default = p.get(c"idleMs")?.number()?;
    if v.nullish()? {
        return Ok(default);
    }
    let n = v.explicit_number()?;
    Ok(if n.is_finite() { n } else { default })
}
pub(super) fn cwd<'a>(ports: L<'a>, r: L<'a>, o: L<'a>) -> Result<L<'a>> {
    let home = with_default(o.get(c"homeDir")?, ports.get(c"homeDir")?)?;
    let path = ports.get(c"path")?;
    let exists = with_default(o.get(c"existsSync")?, ports.get(c"existsSync")?)?;
    let typ = r.optional(c"type")?;
    let type_name = if typ.string()?.is_some() {
        s(typ)?
    } else {
        String::new()
    };
    let owner = fields(ports, &[("record", r), ("exists", exists)])?;
    let login = function(owner, "loginExists", 0, 0, |o, _| {
        let r = o.get(c"record")?;
        let yes = yes(r, c"loginFlow")?
            && yes(r, c"cwd")?
            && o.get(c"exists")?.call_plain(&[r.get(c"cwd")?])?.truthy()?;
        flag(o, yes)
    })?;
    let wt = function(owner, "worktreeExists", 0, 0, |o, _| {
        let r = o.get(c"record")?;
        let yes = yes(r, c"worktreePath")?
            && o.get(c"exists")?
                .call_plain(&[r.get(c"worktreePath")?])?
                .truthy()?;
        flag(o, yes)
    })?;
    let native = ports.get(c"native")?;
    match s(call(
        native,
        c"chatSessionDirectory",
        &[
            flag(ports, r.truthy()?)?,
            text(ports, &type_name)?,
            text(ports, &state(r)?)?,
            login,
            wt,
        ],
    )?)?
    .as_str()
    {
        "home" => home.call_plain(&[]),
        "aux" => or(
            r.get(c"cwd")?,
            with_default(o.get(c"moduleDir")?, ports.get(c"moduleDir")?)?,
        ),
        "gateway" => {
            let cwd = r.get(c"cwd")?;
            if cwd.truthy()? {
                Ok(cwd)
            } else {
                call(
                    path,
                    c"join",
                    &[
                        home.call_plain(&[])?,
                        text(ports, ".multicc")?,
                        text(ports, "gateway")?,
                    ],
                )
            }
        }
        "login" => r.get(c"cwd"),
        "worktree" => r.get(c"worktreePath"),
        "unavailable" => call(
            path,
            c"join",
            &[
                o.get(c"dataRoot")?,
                text(ports, "unavailable-workspaces")?,
                call(
                    native,
                    c"chatUnavailableWorkspaceStem",
                    &[fallback(r.get(c"id")?, "unknown".into())?],
                )?,
            ],
        ),
        _ => undef(ports),
    }
}
