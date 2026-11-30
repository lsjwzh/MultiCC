use super::*;
fn skipped<'a>(s: L<'a>, why: &str) -> Result<L<'a>> {
    fields(
        s,
        &[
            ("ok", flag(s, false)?),
            ("skipped", flag(s, true)?),
            ("reason", text(s, why)?),
        ],
    )
}
fn blocked_message<'a>(s: L<'a>, r: L<'a>) -> Result<String> {
    let reasons = or(r.get(c"reasons")?, array(s)?)?;
    let has = |word| call(reasons, c"includes", &[text(s, word)?])?.truthy();
    let base = s.get(c"dir")?.get(c"baseBranch")?;
    let base = fold_string(or(base, text(s, "基分支")?)?)?;
    if has("base-dirty")? {
        let files = or(r.get(c"dirtyFiles")?, array(s)?)?;
        let count = length(files)?;
        let mut detail = String::new();
        if count > 0 {
            detail = format!(
                "：{}",
                fold_string(join(slice(files, 0., Some(8.))?, ", ")?)?
            );
        }
        if count > 8 {
            detail.push_str(&format!(" 等 {count} 个"));
        }
        Ok(format!("⚠️ 自动提交未合并：主仓库（{base}）工作区有未提交改动，为免覆盖已暂停合并。请先在主仓库提交或清理{detail}；处理后下一轮结束会自动重试。"))
    } else if has("base-not-checked-out")? {
        Ok(format!("⚠️ 自动提交未合并：主仓库当前没有切在 {base} 分支上。请切回 {base} 后，下一轮结束会自动重试。"))
    } else if has("busy")? || has("leased")? || has("active")? {
        Ok("⚠️ 自动提交未合并：工作区正被其他 git 操作占用，下一轮结束会自动重试。".into())
    } else {
        Ok(format!(
            "⚠️ 自动提交未合并：{}",
            fold_string(or(
                join(reasons, ", ")?,
                or(r.get(c"error")?, text(s, "未知原因")?)?
            )?)?
        ))
    }
}
fn report<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let r = a[0];
    let d = f.get(c"deps")?;
    let id = f.get(c"id")?;
    let blocked = r.get(c"blocked")?.truthy()?;
    if blocked {
        let reasons = join(or(r.get(c"reasons")?, array(f)?)?, ", ")?;
        let message = or(reasons, or(r.get(c"error")?, text(f, "unknown")?)?)?;
        merge::warn(
            d,
            &format!(
                "[multicc] auto-commit merge {} blocked: {}",
                s(id)?,
                s(message)?
            ),
        )?;
    }
    if callable(d.get(c"chatBroadcast")?)? {
        let msg = if blocked {
            blocked_message(f, r)?
        } else if r.get(c"ok")?.truthy()? {
            if r.get(c"merged")?.truthy()? {
                format!(
                    "✓ 自动提交完成：已合并 {} 个提交回基分支{}",
                    s(r.get(c"commits")?)?,
                    if r.get(c"committed")?.truthy()? {
                        "（含本次自动提交）"
                    } else {
                        ""
                    }
                )
            } else {
                "✓ 自动提交：没有新提交需要合并".into()
            }
        } else if r.get(c"conflicts")?.truthy()? && length(r.get(c"conflicts")?)? > 0 {
            format!(
                "⚠️ 自动提交冲突：请先手动合并。冲突文件：{}",
                s(join(r.get(c"conflicts")?, ", ")?)?
            )
        } else {
            format!(
                "自动提交失败：{}",
                s(or(r.get(c"error")?, text(f, "unknown")?)?)?
            )
        };
        call(
            d,
            c"chatBroadcast",
            &[
                id,
                fields(
                    f,
                    &[
                        ("type", text(f, "system")?),
                        ("subtype", text(f, "auto_commit")?),
                        ("message", text(f, &msg)?),
                    ],
                )?,
            ],
        )?;
    }
    Ok(r)
}
pub(super) fn run<'a>(state: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(state, || {
        let d = state.get(c"deps")?;
        let records = d.get(c"records")?;
        let requested = get(records, a[0])?;
        let owner = requested.optional(c"workspaceOwnerSessionId")?;
        let session = if owner.truthy()? {
            get(records, owner)?
        } else {
            requested
        };
        if !session.truthy()? {
            return skipped(state, "session_not_found");
        }
        if session.get(c"autoCommit")?.equals(flag(state, false)?)? {
            return skipped(state, "auto_commit_off");
        }
        let path = session.get(c"worktreePath")?;
        if !path.truthy()?
            || !session.get(c"branch")?.truthy()?
            || !call(d, c"existsSync", &[path])?.truthy()?
        {
            return skipped(state, "no_worktree");
        }
        if session.get(c"workspaceState")?.is_string("hibernated")? {
            return skipped(state, "hibernated");
        }
        let dir = get(d.get(c"directories")?, session.get(c"dirId")?)?;
        if !dir.truthy()? {
            return skipped(state, "directory_not_found");
        }
        let id = session.get(c"id")?;
        let inflight = state.get(c"inflight")?;
        if has(inflight, id)? {
            return skipped(state, "inflight");
        }
        let f = fields(
            state,
            &[
                ("state", state),
                ("deps", d),
                ("session", session),
                ("dir", dir),
                ("id", id),
                ("inflight", inflight),
            ],
        )?;
        call(inflight, c"add", &[id])?;
        let work = async_result(state, || cache::fresh(state, &mut [dir, session]))?;
        let result = then(work, f, |f, a| {
            if !a[0].optional(c"mergeReady")?.is_true()? {
                return fields(
                    f,
                    &[
                        ("ok", flag(f, true)?),
                        ("merged", flag(f, false)?),
                        ("skipped", flag(f, true)?),
                        ("reason", text(f, "nothing_to_merge")?),
                    ],
                );
            }
            let result = merge::execute(
                f.get(c"state")?,
                &mut [
                    f.get(c"dir")?,
                    f.get(c"session")?,
                    fields(f, &[("origin", text(f, "auto")?)])?,
                ],
            )?;
            then(result, f, report)
        })?;
        let result = recover(result, f, |f, a| {
            merge::warn(
                f.get(c"deps")?,
                &format!(
                    "[multicc] auto-commit merge {} failed: {}",
                    s(f.get(c"id")?)?,
                    s(error_text(a[0])?)?
                ),
            )?;
            failed(a[0])
        })?;
        call(
            result,
            c"finally",
            &[function(f, "releaseAutoCommit", 0, 0, |f, _| {
                delete(f.get(c"inflight")?, f.get(c"id")?)?;
                undef(f)
            })?],
        )
    })
}
