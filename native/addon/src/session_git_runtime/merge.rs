use super::*;

pub(super) fn warn<'a>(d: L<'a>, detail: &str) -> Result<()> {
    call(d.get(c"logger")?, c"warn", &[text(d, detail)?])?;
    Ok(())
}
fn event<'a>(f: L<'a>, kind: &str, detail: &str) -> Result<()> {
    call(
        f.get(c"deps")?,
        c"appendEvent",
        &[
            f.get(c"dir")?.get(c"id")?,
            text(f, kind)?,
            text(f, detail)?,
            f.get(c"session")?.get(c"id")?,
        ],
    )?;
    Ok(())
}
fn broadcast<'a>(f: L<'a>, value: L<'a>) -> Result<()> {
    let dto = fields(
        f,
        &[
            ("type", text(f, "merge_status")?),
            ("sessionId", f.get(c"session")?.get(c"id")?),
        ],
    )?;
    let task = f.get(c"taskId")?;
    if task.truthy()? {
        dto.set(c"taskId", task)?;
    }
    dto.set(c"mergeState", value)?;
    call(
        f.get(c"deps")?,
        c"workspaceBroadcast",
        &[f.get(c"dir")?.get(c"id")?, dto],
    )?;
    Ok(())
}
fn refresh(f: L<'_>) -> Result<L<'_>> {
    let read = cache::fresh(f.get(c"state")?, &mut [f.get(c"dir")?, f.get(c"session")?])?;
    then(read, f, |f, a| {
        broadcast(f, a[0])?;
        undef(f)
    })
}
fn skip(f: L<'_>, why: &str, msg: &str) -> Result<()> {
    push(
        f.get(c"out")?,
        fields(
            f,
            &[
                ("id", f.get(c"session")?.get(c"id")?),
                ("skipped", flag(f, true)?),
                ("reason", text(f, why)?),
            ],
        )?,
    )?;
    event(f, "sync_skipped", msg)
}
fn sync_result<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let id = f.get(c"session")?.get(c"id")?;
    if r.get(c"ok")?.truthy()? && r.get(c"merged")?.truthy()? {
        let commits = r.get(c"commits")?;
        push(
            f.get(c"out")?,
            fields(f, &[("id", id), ("commits", commits)])?,
        )?;
        event(
            f,
            "synced",
            &format!(
                "自动同步 {} 个提交（{} 合并后）",
                s(commits)?,
                s(f.get(c"dir")?.get(c"baseBranch")?)?
            ),
        )?;
    } else if !r.get(c"ok")?.truthy()?
        && r.get(c"conflicts")?.truthy()?
        && length(r.get(c"conflicts")?)? > 0
    {
        let conflicts = r.get(c"conflicts")?;
        push(
            f.get(c"out")?,
            fields(
                f,
                &[
                    ("id", id),
                    ("conflict", flag(f, true)?),
                    ("files", conflicts),
                ],
            )?,
        )?;
        event(
            f,
            "sync_conflict",
            &format!(
                "自动同步遇冲突，需手动处理：{}",
                s(join(slice(conflicts, 0., Some(5.))?, ", ")?)?
            ),
        )?;
    } else {
        return undef(f);
    }
    refresh(f)
}
fn sync_one(f: L<'_>) -> Result<L<'_>> {
    let session = f.get(c"session")?;
    let dir = f.get(c"dir")?;
    let d = f.get(c"deps")?;
    if busy(f.get(c"state")?, &mut [session.get(c"id")?])?.truthy()? {
        skip(f, "active", "自动同步已跳过：会话仍 active")?;
        return undef(f);
    }
    then(
        call(d, c"gitWorktreeMergeState", &[dir, session])?,
        f,
        |f, a| {
            let info = a[0];
            if info.get(c"dirty")?.truthy()? {
                skip(f, "dirty", "自动同步已跳过：worktree 有未提交改动")?;
                broadcast(f, info)?;
                return undef(f);
            }
            if info.get(c"ahead")?.number()? > 0. {
                skip(
                    f,
                    "unmerged",
                    "自动同步已跳过：worktree 有尚未合回主分支的提交",
                )?;
                broadcast(f, info)?;
                return undef(f);
            }
            let check = function(f, "activeCheck", 0, 0, |f, _| {
                busy(f.get(c"state")?, &mut [f.get(c"session")?.get(c"id")?])
            })?;
            let options = fields(
                f,
                &[("abortOnConflict", flag(f, true)?), ("activeCheck", check)],
            )?;
            let job = call(
                f.get(c"deps")?,
                c"gitSyncFromBase",
                &[f.get(c"dir")?, f.get(c"session")?, options],
            )?;
            then(job, f, sync_result)
        },
    )
}
fn advance(f: L<'_>) -> Result<L<'_>> {
    let d = f.get(c"deps")?;
    let dir = f.get(c"dir")?;
    loop {
        let row = call(f.get(c"iterator")?, c"next", &[])?;
        if row.get(c"done")?.truthy()? {
            break;
        }
        let r = row.get(c"value")?;
        let path = r.get(c"worktreePath")?;
        if r.get(c"id")?.equals(f.get(c"except")?)?
            || !r.get(c"dirId")?.equals(dir.get(c"id")?)?
            || r.get(c"workspaceOwnerSessionId")?.truthy()?
            || !path.truthy()?
            || !r.get(c"branch")?.truthy()?
            || !call(d, c"existsSync", &[path])?.truthy()?
        {
            continue;
        }
        let member = copy(f, &[("session", r)])?;
        let op = async_result(member, || sync_one(member))?;
        let op = recover(op, member, |member, a| {
            warn(
                member.get(c"deps")?,
                &format!(
                    "[multicc] auto-sync sibling {} failed: {}",
                    s(member.get(c"session")?.get(c"id")?)?,
                    s(error_text(a[0])?)?
                ),
            )?;
            undef(member)
        })?;
        return then(op, f, |f, _| advance(f));
    }
    let out = f.get(c"out")?;
    if length(out)? > 0 {
        call(
            d.get(c"logger")?,
            c"log",
            &[text(
                d,
                &format!(
                    "[multicc] auto-synced {} sibling worktree(s) after merge into {}",
                    length(out)?,
                    s(dir.get(c"baseBranch")?)?
                ),
            )?],
        )?;
    }
    Ok(out)
}
pub(super) fn siblings<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let d = s.get(c"deps")?;
        let f = fields(
            s,
            &[
                ("state", s),
                ("dir", a[0]),
                ("except", a[1]),
                ("deps", d),
                ("out", array(s)?),
                ("iterator", call(d.get(c"records")?, c"values", &[])?),
            ],
        )?;
        advance(f)
    })
}

pub(super) fn execute<'a>(state: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(state, || {
        let (dir, session) = (a[0], a[1]);
        let d = state.get(c"deps")?;
        let options = default_object(a[2])?;
        let f = fields(
            state,
            &[
                ("state", state),
                ("deps", d),
                ("dir", dir),
                ("session", session),
                ("taskId", options.get(c"taskId")?),
                (
                    "auto",
                    flag(state, options.get(c"origin")?.is_string("auto")?)?,
                ),
            ],
        )?;
        let pending = call(d, c"gitMergeBack", &[dir, session])?;
        let work = call(
            pending,
            c"catch",
            &[function(f, "mergeFailed", 1, 1, |f, a| {
                warn(
                    f.get(c"deps")?,
                    &format!(
                        "[multicc] merge {} failed: {}",
                        s(f.get(c"session")?.get(c"id")?)?,
                        s(error_text(a[0])?)?
                    ),
                )?;
                failed(a[0])
            })?],
        )?;
        then(work, f, |f, a| {
            let r = a[0];
            if !r.get(c"ok")?.truthy()? {
                return Ok(r);
            }
            let base = s(f.get(c"dir")?.get(c"baseBranch")?)?;
            let merged = r.get(c"merged")?.truthy()?;
            let commits = s(r.get(c"commits")?)?;
            let detail = if merged {
                format!("{commits} commit(s)")
            } else {
                "nothing to merge".into()
            };
            let label = if f.get(c"auto")?.is_true()? {
                "auto-commit merge"
            } else {
                "merge"
            };
            call(
                f.get(c"deps")?.get(c"logger")?,
                c"log",
                &[text(
                    f,
                    &format!(
                        "[multicc] {label} {} → {base}: {detail}",
                        s(f.get(c"session")?.get(c"branch")?)?
                    ),
                )?],
            )?;
            let detail = if merged {
                format!("{commits} 个提交 → {base}")
            } else {
                "无新提交".into()
            };
            event(f, "merged", &detail)?;
            f.set(c"result", r)?;
            then(refresh(f)?, f, |f, _| {
                let r = f.get(c"result")?;
                if r.get(c"merged")?.truthy()? {
                    let sync = siblings(
                        f.get(c"state")?,
                        &mut [f.get(c"dir")?, f.get(c"session")?.get(c"id")?],
                    )?;
                    let _ = recover(sync, f, |f, a| {
                        warn(
                            f.get(c"deps")?,
                            &format!(
                                "[multicc] auto-sync sibling worktrees failed: {}",
                                s(error_text(a[0])?)?
                            ),
                        )?;
                        undef(f)
                    })?;
                }
                Ok(r)
            })
        })
    })
}
