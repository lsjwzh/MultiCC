//! Task deletion and workspace ownership. Live stores and queued IO are ports;
//! policy and Promise continuations stay here, without copying mutable records.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn rows(v: L<'_>) -> Result<Vec<L<'_>>> {
    let mut out = Vec::new();
    v.for_each(|r| {
        out.push(r);
        Ok(())
    })?;
    Ok(out)
}
fn values(v: L<'_>) -> Result<Vec<L<'_>>> {
    rows(call(v.global()?.get(c"Object")?, c"values", &[v])?)
}
fn records(s: L<'_>) -> Result<Vec<L<'_>>> {
    rows(call(s.get(c"deps")?.get(c"records")?, c"values", &[])?)
}
fn dep<'a>(s: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    s.get(c"deps")?.get(k)?.call_plain(a)
}
fn board(s: L<'_>) -> Result<L<'_>> {
    dep(s, c"getBoard", &[])
}
fn tasks(s: L<'_>) -> Result<Vec<L<'_>>> {
    values(board(s)?.get(c"tasks")?)
}
fn has(ids: L<'_>, id: L<'_>) -> Result<bool> {
    call(ids, c"includes", &[id])?.truthy()
}
fn refs(t: L<'_>) -> Result<Vec<L<'_>>> {
    let r = t.get(c"refs")?;
    if r.truthy()? {
        rows(r)
    } else {
        Ok(vec![])
    }
}
fn owns(t: L<'_>, id: L<'_>) -> Result<bool> {
    if t.get(c"chatSessionId")?.equals(id)? {
        return Ok(true);
    }
    for r in refs(t)? {
        if r.get(c"sessionId")?.equals(id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn sessions<'a>(s: L<'a>, task: L<'a>, ids: L<'a>) -> Result<Vec<L<'a>>> {
    let mut ts = vec![];
    for t in tasks(s)? {
        if has(ids, t.get(c"id")?)? {
            ts.push(t);
        }
    }
    let mut out = vec![];
    for r in records(s)? {
        let mut yes = has(ids, r.get(c"taskBoundTaskId")?)?
            || has(ids, r.get(c"taskState")?.optional(c"taskId")?)?
            || r.get(c"id")?.equals(task.get(c"chatSessionId")?)?;
        if !yes {
            for t in &ts {
                if owns(*t, r.get(c"id")?)? {
                    yes = true;
                    break;
                }
            }
        }
        if yes {
            out.push(r);
        }
    }
    Ok(out)
}
fn worktrees<'a>(s: L<'a>, ids: L<'a>) -> Result<Vec<L<'a>>> {
    let mut out = vec![];
    for t in tasks(s)? {
        if has(ids, t.get(c"id")?)?
            && t.get(c"worktreePath")?.truthy()?
            && t.get(c"branch")?.truthy()?
        {
            out.push(t);
        }
    }
    Ok(out)
}
fn others<'a>(s: L<'a>, ids: L<'a>) -> Result<Vec<L<'a>>> {
    let mut out = vec![];
    for t in tasks(s)? {
        if !has(ids, t.get(c"id")?)? {
            out.push(t);
        }
    }
    Ok(out)
}
fn arr<'a>(s: L<'a>, vs: &[L<'a>]) -> Result<L<'a>> {
    let a = array(s)?;
    for v in vs {
        call(a, c"push", &[*v])?;
    }
    Ok(a)
}
fn fail(s: L<'_>, code: &str) -> napi::Error {
    match error_value(s, code).and_then(|e| {
        e.set(c"code", text(s, code)?)?;
        Ok(e)
    }) {
        Ok(e) => e.throw_error(),
        Err(e) => e,
    }
}
fn reasons_fail<'a>(s: L<'a>, rs: &[&str]) -> Result<L<'a>> {
    let e = error_value(s, rs[0])?;
    e.set(c"code", text(s, rs[0])?)?;
    e.set(
        c"reasons",
        s.from_value(&V::Array(rs.iter().map(|r| V::from(*r)).collect()))?,
    )?;
    Err(e.throw_error())
}
fn removal(s: L<'_>, r: L<'_>, fallback: &str) -> Result<()> {
    if r.get(c"ok")?.truthy()? {
        return Ok(());
    }
    let rs = r.get(c"reasons")?;
    let a = array(s)?;
    if rs.truthy()? {
        for reason in rows(rs)? {
            call(
                a,
                c"push",
                &[if reason.is_string("dirty")? {
                    text(s, "task_workspace_dirty")?
                } else if reason.is_string("unmerged")? {
                    text(s, "task_workspace_unmerged")?
                } else {
                    reason
                }],
            )?;
        }
    }
    let code = r.get(c"code")?;
    let code = if code.truthy()? {
        code
    } else if a.get(c"length")?.number()? > 0. {
        a.element(0)?
    } else {
        text(s, fallback)?
    };
    let e = s.global()?.get(c"Error")?.construct(&[code])?;
    e.set(c"code", code)?;
    if a.get(c"length")?.number()? > 0. {
        e.set(c"reasons", a)?;
    }
    Err(e.throw_error())
}
fn open(s: L<'_>, id: L<'_>) -> Result<bool> {
    s.get(c"ports")?
        .get(c"isOpenRunState")?
        .call_plain(&[dep(s, c"getRunState", &[id])?])?
        .truthy()
}
fn busy(s: L<'_>, id: L<'_>) -> Result<bool> {
    let f = s.get(c"deps")?.get(c"isSessionBusy")?;
    if f.undefined()? {
        Ok(false)
    } else {
        f.call_plain(&[id])?.truthy()
    }
}
fn idle<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    for r in sessions(s, a[0], a[1])? {
        let id = r.get(c"id")?;
        let dedicated = has(a[1], r.get(c"taskBoundTaskId")?)?;
        let selected = has(
            a[1],
            call(dep(s, c"getShell", &[])?, c"stateTarget", &[id])?.get(c"taskId")?,
        )?;
        let current = has(a[1], r.get(c"taskState")?.optional(c"taskId")?)?
            || has(
                a[1],
                dep(s, c"getState", &[id])?.optional(c"_currentTaskId")?,
            )?;
        if (dedicated || selected || current) && (open(s, id)? || busy(s, id)?) {
            return Err(fail(s, "task_busy"));
        }
    }
    undef(s)
}
fn dir<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(s.get(c"deps")?.get(c"directories")?, c"get", &[id])
}
fn task_dir<'a>(s: L<'a>, t: L<'a>) -> Result<L<'a>> {
    s.get(c"ports")?
        .get(c"taskDirId")?
        .call_plain(&[board(s)?, t])
}
fn git<'a>(c: L<'a>, path: L<'a>, args: Vec<String>) -> Result<L<'a>> {
    c.get(c"s")?
        .get(c"ports")?
        .get(c"git")?
        .get(c"gitRun")?
        .call_plain(&[
            path,
            c.from_value(&V::Array(args.into_iter().map(V::from).collect()))?,
        ])
}
fn unverifiable<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    reasons_fail(c, &["task_workspace_unverifiable"])
}
fn safe<'a>(s: L<'a>, d: L<'a>, r: L<'a>) -> Result<L<'a>> {
    async_result(s, || {
        if !d.truthy()? {
            return Err(fail(s, "directory_not_found"));
        }
        let c = fields(s, &[("s", s), ("dir", d), ("record", r)])?;
        let p = s
            .get(c"ports")?
            .get(c"git")?
            .get(c"gitWorktreeMergeState")?
            .call_plain(&[d, r])?;
        then(p, c, safety)
    })
}
fn safety<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = c.get(c"record")?;
    let d = c.get(c"dir")?;
    let v = a[0];
    c.set(c"safety", v)?;
    if !r.get(c"worktreePath")?.truthy()?
        || !r.get(c"branch")?.truthy()?
        || (v.get(c"reason")?.truthy()? && !v.get(c"worktreeMissing")?.truthy()?)
        || v.get(c"conflict")?.truthy()?
    {
        return unverifiable(c, &mut []);
    }
    if v.get(c"worktreeMissing")?.truthy()? {
        let p = async_result(c, || {
            git(
                c,
                d.get(c"path")?,
                vec![
                    "for-each-ref".into(),
                    "--format=%(refname)".into(),
                    format!("refs/heads/{}", fold_string(r.get(c"branch")?)?),
                ],
            )
        })?;
        let p = then(p, c, missing_refs)?;
        // Only Git proof failures are collapsed, not the final unmerged verdict.
        let p = recover(p, c, |c, _| {
            c.set(c"proofFailed", flag(c, true)?)?;
            undef(c)
        })?;
        return then(p, c, missing_done);
    }
    let mut reasons = vec![];
    if v.get(c"dirty")?.truthy()? {
        reasons.push("task_workspace_dirty");
    }
    if v.get(c"ahead")?.number()? > 0. {
        reasons.push("task_workspace_unmerged");
    }
    if !call(
        c.global()?.get(c"Number")?,
        c"isFinite",
        &[v.get(c"ahead")?],
    )?
    .truthy()?
    {
        reasons.push("task_workspace_unverifiable");
    }
    if !reasons.is_empty() {
        return reasons_fail(c, &reasons);
    }
    let p = async_result(c, || {
        git(
            c,
            r.get(c"worktreePath")?,
            vec![
                "symbolic-ref".into(),
                "--quiet".into(),
                "--short".into(),
                "HEAD".into(),
            ],
        )
    })?;
    let p = recover(then(p, c, current_branch)?, c, |c, _| {
        c.set(c"proofFailed", flag(c, true)?)?;
        undef(c)
    })?;
    then(p, c, |c, _| {
        let mut reasons = vec![];
        if c.get(c"mismatch")?.truthy()? {
            reasons.push("task_workspace_unverifiable");
        }
        if c.get(c"noBase")?.truthy()? || c.get(c"proofFailed")?.truthy()? {
            reasons.push("task_workspace_unverifiable");
        }
        if reasons.is_empty() {
            undef(c)
        } else {
            reasons_fail(c, &reasons)
        }
    })
}
fn base(c: L<'_>) -> Result<L<'_>> {
    let b = c.get(c"dir")?.get(c"baseBranch")?;
    if b.truthy()? {
        Ok(b)
    } else {
        c.get(c"safety")?.get(c"baseBranch")
    }
}
fn ancestor(c: L<'_>) -> Result<L<'_>> {
    let b = base(c)?;
    if !b.truthy()? {
        return Err(fail(c, "base branch unavailable"));
    }
    git(
        c,
        c.get(c"dir")?.get(c"path")?,
        vec![
            "merge-base".into(),
            "--is-ancestor".into(),
            format!(
                "refs/heads/{}",
                fold_string(c.get(c"record")?.get(c"branch")?)?
            ),
            format!("refs/heads/{}", fold_string(b)?),
        ],
    )
}
fn current_branch<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    c.set(
        c"mismatch",
        flag(c, !a[0].equals(c.get(c"record")?.get(c"branch")?)?)?,
    )?;
    if !base(c)?.truthy()? {
        c.set(c"noBase", flag(c, true)?)?;
        return undef(c);
    }
    ancestor(c)
}

fn missing_refs<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rf = format!(
        "refs/heads/{}",
        fold_string(c.get(c"record")?.get(c"branch")?)?
    );
    if !fold_string(a[0])?.split('\n').any(|v| v == rf) {
        return undef(c);
    }
    then(
        git(
            c,
            c.get(c"dir")?.get(c"path")?,
            vec!["worktree".into(), "list".into(), "--porcelain".into()],
        )?,
        c,
        missing_checkouts,
    )
}
fn missing_checkouts<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let rf = format!(
        "refs/heads/{}",
        fold_string(c.get(c"record")?.get(c"branch")?)?
    );
    if fold_string(a[0])?
        .split('\n')
        .any(|v| v == format!("branch {rf}"))
    {
        return Err(fail(c, "branch still checked out"));
    }
    let b = base(c)?;
    if !b.truthy()? {
        return Err(fail(c, "base branch unavailable"));
    }
    then(
        git(
            c,
            c.get(c"dir")?.get(c"path")?,
            vec![
                "rev-list".into(),
                "--count".into(),
                format!("refs/heads/{}..{rf}", fold_string(b)?),
            ],
        )?,
        c,
        missing_ahead,
    )
}
fn missing_ahead<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let n = a[0].explicit_number()?;
    if !n.is_finite() || n < 0. || n.fract() != 0. {
        return Err(fail(c, "invalid commit count"));
    }
    if n > 0. {
        c.set(c"unmerged", flag(c, true)?)?;
        undef(c)
    } else {
        ancestor(c)
    }
}
fn missing_done<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if c.get(c"proofFailed")?.truthy()? {
        unverifiable(c, &mut [])
    } else if c.get(c"unmerged")?.truthy()? {
        reasons_fail(c, &["task_workspace_unmerged"])
    } else {
        undef(c)
    }
}

fn context<'a>(s: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("s", s),
            ("task", a[0]),
            ("ids", a[1]),
            ("options", default_object(a[2])?),
        ],
    )
}
fn prepare<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        idle(s, &mut [a[0], a[1]])?;
        let c = context(s, a)?;
        c.set(c"targets", arr(s, &sessions(s, a[0], a[1])?)?)?;
        c.set(c"others", arr(s, &others(s, a[1])?)?)?;
        c.set(c"index", num(s, 0.)?)?;
        prepare_record(c, &mut [])
    })
}
fn next(c: L<'_>) -> Result<Option<L<'_>>> {
    let i = c.get(c"index")?.number()? as u32;
    let a = c.get(c"targets")?;
    if i >= a.get(c"length")?.number()? as u32 {
        Ok(None)
    } else {
        c.set(c"index", num(c, (i + 1) as f64)?)?;
        Ok(Some(a.element(i)?))
    }
}
fn checked<'a>(c: L<'a>, r: L<'a>, d: L<'a>, after: Action) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let sub = fields(c, &[("s", s), ("c", c), ("record", r)])?;
    let p = then(safe(s, d, r)?, sub, |sub, _| {
        let c = sub.get(c"c")?;
        let p = sub.get(c"record")?.get(c"worktreePath")?;
        if c.get(c"options")?.get(c"automatic")?.truthy()?
            && p.truthy()?
            && std::path::Path::new(&fold_string(p)?).exists()
        {
            return then(
                git(
                    sub,
                    p,
                    vec![
                        "ls-files".into(),
                        "--others".into(),
                        "--ignored".into(),
                        "--exclude-standard".into(),
                        "-z".into(),
                        "--directory".into(),
                    ],
                )?,
                sub,
                |sub, a| {
                    if a[0].truthy()? {
                        Err(fail(sub, "task_workspace_ignored"))
                    } else {
                        undef(sub)
                    }
                },
            );
        }
        undef(sub)
    })?;
    then(p, c, after)
}
fn prepare_record<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let ids = c.get(c"ids")?;
    while let Some(r) = next(c)? {
        if !has(ids, r.get(c"taskBoundTaskId")?)? {
            continue;
        }
        for t in rows(c.get(c"others")?)? {
            if owns(t, r.get(c"id")?)? {
                return Err(fail(c, "task_session_shared"));
            }
        }
        if r.get(c"retiredWorktrees")?.optional(c"length")?.truthy()? {
            return Err(fail(c, "shell_workspace_referenced"));
        }
        for v in records(s)? {
            if v.get(c"workspaceOwnerSessionId")?.equals(r.get(c"id")?)? {
                return Err(fail(c, "shell_workspace_referenced"));
            }
        }
        if !c.get(c"options")?.get(c"force")?.truthy()?
            && r.get(c"worktreePath")?.truthy()?
            && !r.get(c"workspaceOwnerSessionId")?.truthy()?
        {
            return checked(c, r, dir(s, r.get(c"dirId")?)?, prepare_record);
        }
    }
    c.set(c"targets", arr(c, &worktrees(s, ids)?)?)?;
    c.set(c"index", num(c, 0.)?)?;
    prepare_tree(c, &mut [])
}
fn prepare_tree<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    while let Some(t) = next(c)? {
        for o in rows(c.get(c"others")?)? {
            if o.get(c"worktreePath")?.equals(t.get(c"worktreePath")?)? {
                return Err(fail(c, "shell_workspace_referenced"));
            }
        }
        if !c.get(c"options")?.get(c"force")?.truthy()? {
            return checked(c, t, dir(s, task_dir(s, t)?)?, prepare_tree);
        }
    }
    undef(c)
}
fn purge<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let c = context(s, a)?;
        then(prepare(s, a)?, c, purge_start)
    })
}
fn purge_start<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let ids = c.get(c"ids")?;
    c.set(c"sessions", arr(c, &sessions(s, c.get(c"task")?, ids)?)?)?;
    c.set(c"others", arr(c, &others(s, ids)?)?)?;
    let owned = array(c)?;
    for t in tasks(s)? {
        if has(ids, t.get(c"id")?)? {
            for r in refs(t)? {
                call(owned, c"push", &[r])?;
            }
        }
    }
    c.set(c"owned", owned)?;
    c.set(c"targets", arr(c, &worktrees(s, ids)?)?)?;
    c.set(c"index", num(c, 0.)?)?;
    purge_tree(c, &mut [])
}
fn purge_tree<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    let ids = c.get(c"ids")?;
    while let Some(t) = next(c)? {
        let mut skip = false;
        for r in rows(c.get(c"sessions")?)? {
            if has(ids, r.get(c"taskBoundTaskId")?)?
                && !r.get(c"workspaceOwnerSessionId")?.truthy()?
                && r.get(c"worktreePath")?.equals(t.get(c"worktreePath")?)?
            {
                skip = true;
                break;
            }
        }
        if skip {
            continue;
        }
        let d = dir(s, task_dir(s, t)?)?;
        let opts = fields(
            c,
            &[
                ("baseBranch", d.get(c"baseBranch")?),
                (
                    "force",
                    flag(c, c.get(c"options")?.get(c"force")?.truthy()?)?,
                ),
            ],
        )?;
        let p = s
            .get(c"ports")?
            .get(c"git")?
            .get(c"gitWorktreeRemove")?
            .call_plain(&[
                d.get(c"path")?,
                t.get(c"worktreePath")?,
                t.get(c"branch")?,
                opts,
            ])?;
        return then(p, c, |c, a| {
            removal(c, a[0], "worktree_remove_refused")?;
            purge_tree(c, &mut [])
        });
    }
    call(dep(s, c"getShell", &[])?, c"purgeTasks", &[ids])?;
    c.set(c"targets", c.get(c"sessions")?)?;
    c.set(c"index", num(c, 0.)?)?;
    purge_record(c, &mut [])
}
// Pass message IDs to the queue: the history owner reads its current transcript
// at the queue head. Shared evidence is excluded even when it has this taskId.
// Do not timeout accepted writes: failure keeps the task retryable and an
// unsettled write must continue to serialize subsequent same-session writes.
fn purge_record<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"s")?;
    while let Some(r) = next(c)? {
        c.set(c"record", r)?;
        let id = r.get(c"id")?;
        let set = c.global()?.get(c"Set")?;
        let shared = set.construct(&[])?;
        let owned = set.construct(&[])?;
        let mut shared_history = false;
        for t in rows(c.get(c"others")?)? {
            for rf in refs(t)? {
                if rf.get(c"sessionId")?.equals(id)? {
                    for k in [c"userMsgId", c"assistantMsgId"] {
                        let v = rf.get(k)?;
                        if v.truthy()? {
                            call(shared, c"add", &[v])?;
                        }
                    }
                }
            }
        }
        for rf in rows(c.get(c"owned")?)? {
            if rf.get(c"sessionId")?.equals(id)? {
                for k in [c"userMsgId", c"assistantMsgId"] {
                    let v = rf.get(k)?;
                    if v.truthy()? {
                        call(owned, c"add", &[v])?;
                    }
                }
            }
        }
        let history = dep(s, c"getHistory", &[id])?;
        for t in rows(c.get(c"others")?)? {
            for rf in refs(t)? {
                if rf.get(c"sessionId")?.equals(id)?
                    && !rf.get(c"userMsgId")?.truthy()?
                    && !rf.get(c"assistantMsgId")?.truthy()?
                {
                    shared_history = true;
                }
            }
        }
        let drop = array(c)?;
        if !shared_history {
            for m in rows(history)? {
                let mid = m.get(c"id")?;
                if !call(shared, c"has", &[mid])?.truthy()?
                    && (has(c.get(c"ids")?, m.get(c"taskId")?)?
                        || call(owned, c"has", &[mid])?.truthy()?)
                    && mid.truthy()?
                {
                    call(drop, c"push", &[mid])?;
                }
            }
        }
        if drop.get(c"length")?.number()? > 0. {
            return then(
                dep(
                    s,
                    c"dropHistoryMessages",
                    &[id, drop, fields(c, &[("reason", text(c, "task-delete")?)])?],
                )?,
                c,
                |c, _| match purge_state(c)? {
                    Some(job) => Ok(job),
                    None => purge_record(c, &mut []),
                },
            );
        }
        if let Some(job) = purge_state(c)? {
            return Ok(job);
        }
    }
    dep(s, c"persist", &[])?;
    undef(c)
}
// A shared or unowned history completes synchronously; the caller can advance
// the iterator without growing the native stack or introducing a Promise turn.
fn purge_state(c: L<'_>) -> Result<Option<L<'_>>> {
    let s = c.get(c"s")?;
    let r = c.get(c"record")?;
    let id = r.get(c"id")?;
    let ids = c.get(c"ids")?;
    if has(ids, r.get(c"taskState")?.optional(c"taskId")?)? {
        dep(s, c"resetTaskState", &[id])?;
    }
    if has(
        ids,
        dep(s, c"getState", &[id])?.optional(c"_currentTaskId")?,
    )? {
        let state = dep(s, c"getState", &[id])?;
        let removed = call(
            c.global()?.get(c"Reflect")?,
            c"deleteProperty",
            &[state, text(c, "_currentTaskId")?],
        )?;
        if !removed.truthy()? {
            return Err(c.type_error("Cannot delete property '_currentTaskId'"));
        }
    }
    if has(ids, r.get(c"taskBoundTaskId")?)? {
        let v = dep(s, c"canDeleteHistory", &[id])?;
        if v.is_true()? || v.optional(c"ok")?.is_true()? {
            return then(dep(s, c"deleteHistory", &[id])?, c, |c, _| {
                let s = c.get(c"s")?;
                let r = c.get(c"record")?;
                let p = dep(
                    s,
                    c"destroySession",
                    &[
                        r,
                        dir(s, r.get(c"dirId")?)?,
                        fields(
                            c,
                            &[(
                                "force",
                                flag(c, c.get(c"options")?.get(c"force")?.truthy()?)?,
                            )],
                        )?,
                    ],
                )?;
                then(p, c, |c, a| {
                    removal(c, a[0], "session_delete_failed")?;
                    purge_record(c, &mut [])
                })
            })
            .map(Some);
        } else if !v.is_false()? && !v.optional(c"reason")?.is_string("shared")? {
            let e = error_value(c, "TASK_HISTORY_REFERENCED")?;
            e.set(c"code", text(c, "TASK_HISTORY_REFERENCED")?)?;
            for k in [c"tasks", c"taskIds"] {
                let a = v.optional(k)?;
                if a.is_array()? {
                    e.set(k, a)?;
                }
            }
            return Err(e.throw_error());
        }
    }
    Ok(None)
}
fn cleanup<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let task = a[0];
        let mut residents = vec![];
        let mut owners = vec![];
        for r in records(s)? {
            if r.get(c"worktreePath")?.equals(task.get(c"worktreePath")?)?
                || r.get(c"branch")?.equals(task.get(c"branch")?)?
            {
                residents.push(r);
            }
        }
        for r in &residents {
            if r.get(c"taskBoundTaskId")?.equals(task.get(c"id")?)?
                && r.get(c"dirId")?.equals(task_dir(s, task)?)?
                && !r.get(c"workspaceOwnerSessionId")?.truthy()?
                && r.get(c"worktreePath")?.equals(task.get(c"worktreePath")?)?
                && r.get(c"branch")?.equals(task.get(c"branch")?)?
                && r.get(c"branch")?
                    .is_string(&format!("multicc/{}", fold_string(r.get(c"id")?)?))?
            {
                owners.push(*r);
            }
        }
        if !residents.is_empty() && (owners.len() != 1 || residents.len() != 1) {
            return blocked(s, "workspace_owner_mismatch", true);
        }
        idle(s, &mut [task, arr(s, &[task.get(c"id")?])?])?;
        if owners.is_empty() {
            return then(a[1].call_plain(&[fields(s, &[])?])?, a[2], |f, a| {
                f.call_plain(&[a[0]])
            });
        }
        let owner = owners[0];
        let f = s.get(c"deps")?.get(c"getHibernation")?;
        let runtime = if f.nullish()? {
            undef(s)?
        } else {
            f.call_plain(&[])?
        };
        if !runtime.optional(c"reclaimMergedWorkspace")?.truthy()? {
            return blocked(s, "workspace_cleanup_unavailable", false);
        }
        let c = fields(s, &[("s", s), ("owner", owner), ("remove", a[1])])?;
        let active = function(c, "activeCheck", 0, 0, |c, _| {
            let s = c.get(c"s")?;
            let id = c.get(c"owner")?.get(c"id")?;
            flag(c, busy(s, id)? || open(s, id)?)
        })?;
        if active.call_plain(&[])?.truthy()?
            || call(runtime, c"isLocked", &[owner.get(c"id")?])?.truthy()?
        {
            return blocked(s, "run_active", true);
        }
        c.set(c"active", active)?;
        let t = fields(s, &[])?;
        t.spread_from(task)?;
        t.set(c"dirId", owner.get(c"dirId")?)?;
        call(
            runtime,
            c"reclaimMergedWorkspace",
            &[
                owner.get(c"id")?,
                t,
                function(c, "remove", 0, 0, |c, _| {
                    c.get(c"remove")?.call_plain(&[fields(
                        c,
                        &[
                            ("sessionId", c.get(c"owner")?.get(c"id")?),
                            ("activeCheck", c.get(c"active")?),
                        ],
                    )?])
                })?,
                a[2],
            ],
        )
    })
}
fn blocked<'a>(s: L<'a>, code: &str, blocked: bool) -> Result<L<'a>> {
    let v = fields(s, &[("ok", flag(s, false)?), ("code", text(s, code)?)])?;
    if blocked {
        v.set(c"blocked", flag(s, true)?)?;
    }
    Ok(v)
}
fn title<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let mutate = s.get(c"deps")?.get(c"mutate")?;
    if !callable(mutate)? {
        return undef(s);
    }
    let c = fields(s, &[("task", a[0]), ("updated", array(s)?)])?;
    mutate.call_plain(&[
        text(s, "task.title-rename")?,
        function(c, "rename", 1, 1, |c, a| {
            let task = c.get(c"task")?;
            for r in rows(call(a[0], c"values", &[])?)? {
                if r.get(c"taskBoundTaskId")?.equals(task.get(c"id")?)? {
                    r.assign(c"label", task.get(c"title")?)?;
                    call(c.get(c"updated")?, c"push", &[pick(r, &[c"id", c"dirId"])?])?;
                }
            }
            undef(c)
        })?,
    ])?;
    for r in rows(c.get(c"updated")?)? {
        let e = fields(
            s,
            &[
                ("type", text(s, "session_updated")?),
                ("sessionId", r.get(c"id")?),
                ("label", a[0].get(c"title")?),
            ],
        )?;
        for (k, id) in [(c"workspaceBroadcast", c"dirId"), (c"chatBroadcast", c"id")] {
            let f = s.get(c"deps")?.get(k)?;
            if !f.nullish()? {
                f.call_plain(&[r.get(id)?, e])?;
            }
        }
    }
    undef(s)
}
#[napi]
pub fn task_lifecycle_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(methods(
        L::new(&env, ports),
        &[("createTaskLifecycleHost", 1, |ports, a| {
            let deps = fields(ports, &[])?;
            // Capture destructured ports once, preserving factory getter order.
            for key in [
                c"records",
                c"getBoard",
                c"getShell",
                c"getHistory",
                c"getState",
                c"getRunState",
                c"isSessionBusy",
                c"dropHistoryMessages",
                c"canDeleteHistory",
                c"deleteHistory",
                c"destroySession",
                c"directories",
                c"persist",
                c"mutate",
                c"resetTaskState",
                c"workspaceBroadcast",
                c"chatBroadcast",
                c"getHibernation",
            ] {
                deps.set(key, a[0].get(key)?)?;
            }
            let s = fields(ports, &[("ports", ports), ("deps", deps)])?;
            defaulted_methods(
                s,
                &[
                    ("assertTaskIdle", 2, 2, idle),
                    ("prepareTaskDelete", 2, 3, prepare),
                    ("purgeTaskData", 2, 3, purge),
                    ("syncTaskTitle", 1, 1, title),
                    ("withTaskWorktreeCleanup", 3, 3, cleanup),
                ],
            )
        })],
    )?
    .raw())
}
