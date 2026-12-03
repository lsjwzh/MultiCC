//! Per-runtime Git refresh scheduling, merge effects, and captured gateway ports.
mod auto;
mod cache;
mod merge;
use crate::event_push_ports::util::*;
use multicc_core::session_git as git;
use napi_derive::napi;

fn task_worktree(get_board: L<'_>) -> Result<L<'_>> {
    get_board.call_plain(&[])?.optional(c"taskWorktree")
}

fn error_text(e: L<'_>) -> Result<L<'_>> {
    let stderr = e.optional(c"stderr")?;
    if stderr.truthy()? {
        return slice(string(stderr)?, 0., Some(400.));
    }
    let msg = e.optional(c"message")?;
    if msg.truthy()? {
        Ok(msg)
    } else {
        string(or(e, text(e, "unknown error")?)?)
    }
}
fn failed(e: L<'_>) -> Result<L<'_>> {
    let code = e.optional(c"code")?;
    let active = code.is_string("SESSION_ACTIVE")?;
    let out = fields(e, &[("ok", flag(e, false)?)])?;
    if active || code.is_string("SESSION_LEASED")? {
        out.set(c"blocked", flag(e, true)?)?;
        out.set(
            c"reasons",
            strings(e, &[if active { "active" } else { "leased" }])?,
        )?;
    } else {
        out.set(c"code", text(e, "git_operation_failed")?)?;
    }
    for key in [c"operationId", c"queueDepth"] {
        out.set(key, if e.truthy()? { e.get(key)? } else { e })?;
    }
    out.set(
        c"error",
        if active || code.is_string("SESSION_LEASED")? {
            error_text(e)?
        } else {
            text(e, "Git operation failed")?
        },
    )?;
    Ok(out)
}
fn busy<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let d = s.get(c"deps")?;
    let terminals = d.get(c"terminalSessions")?;
    let chats = d.get(c"chatSessions")?;
    let records = d.get(c"records")?;
    if has(terminals, id)? {
        return flag(s, true);
    }
    let owner = or(get(records, id)?.optional(c"workspaceOwnerSessionId")?, id)?;
    let addon = root(s)?.get(c"addon")?;
    let mut active = false;
    call(records, c"values", &[])?.for_each_while(|m| {
        let member = m.get(c"id")?;
        if !member.equals(id)? && or(m.get(c"workspaceOwnerSessionId")?, member)?.equals(owner)? {
            active = has(terminals, member)?
                || call(
                    addon,
                    c"sessionRuntimeIsChatStateBusy",
                    &[get(chats, member)?],
                )?
                .truthy()?;
        }
        Ok(!active)
    })?;
    if active {
        flag(s, true)
    } else {
        call(addon, c"sessionRuntimeIsChatStateBusy", &[get(chats, id)?])
    }
}
fn binary(v: L<'_>) -> Result<L<'_>> {
    call(
        call(v, c"subarray", &[num(v, 0.)?, num(v, 8000.)?])?,
        c"includes",
        &[num(v, 0.)?],
    )
}
fn facts<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let result = async_result(s, || {
        let path = call(root(s)?, c"join", &[a[1], a[2]])?;
        then(a[0].call_plain(&[path])?, s, |s, a| {
            let bin = binary(a[0])?.is_true()?;
            let count = if bin {
                0
            } else {
                git::count_text_lines(&fold_string(call(a[0], c"toString", &[text(s, "utf8")?])?)?)
            };
            fields(
                s,
                &[
                    ("additions", num(s, count as f64)?),
                    ("binary", flag(s, bin)?),
                ],
            )
        })
    })?;
    recover(result, s, |s, _| {
        fields(
            s,
            &[("additions", num(s, 0.)?), ("binary", flag(s, false)?)],
        )
    })
}
fn mount<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let app = a[0];
    let mounted = s.get(c"mounted")?;
    if !callable(app.optional(c"get")?)? || !callable(app.optional(c"post")?)? {
        return Err(s.type_error("[session-git] app must expose get() and post()"));
    }
    if has(mounted, app)? {
        return Ok(app);
    }
    let d = s.get(c"deps")?;
    let ports = pick(
        d,
        &[
            c"records",
            c"directories",
            c"existsSync",
            c"readFile",
            c"gitRunQueued",
            c"gitBaseBranch",
            c"appendEvent",
            c"workspaceBroadcast",
            c"gitMergeBack",
            c"gitSyncFromBase",
            c"gitRebaseResolve",
            c"logger",
        ],
    )?;
    ports.spread_from(defaulted_methods(
        s,
        &[
            ("mergeStateCached", 2, 3, cache::cached),
            ("mergeStateFresh", 2, 2, cache::fresh),
            ("isWorktreeActive", 1, 1, busy),
            ("executeMergeBack", 2, 3, merge::execute),
            ("autoSyncSiblingWorktrees", 2, 2, merge::siblings),
            ("errorText", 1, 1, |_, a| error_text(a[0])),
            ("untrackedFileFacts", 3, 3, facts),
            ("isProbablyBinary", 1, 1, |_, a| binary(a[0])),
        ],
    )?)?;
    let get_board = d.get(c"getTaskBoardRuntime")?;
    if callable(get_board)? {
        ports.spread_from(methods(
            get_board,
            &[
                ("resolveTaskWorktree", 1, |get_board, a| {
                    let worktree = task_worktree(get_board)?;
                    if worktree.nullish()? {
                        return null(get_board);
                    }
                    fallback(call(worktree, c"info", a)?, V::Null)
                }),
                ("cleanupTaskWorktree", 2, |get_board, a| {
                    let worktree = task_worktree(get_board)?;
                    if worktree.nullish()? {
                        return undef(get_board);
                    }
                    call(worktree, c"cleanupWorktree", a)
                }),
            ],
        )?)?;
    } else {
        for k in [c"resolveTaskWorktree", c"cleanupTaskWorktree"] {
            ports.set(
                k,
                callable_default(d.get(k)?, function(s, "unavailable", 0, 0, |s, _| null(s))?)?,
            )?;
        }
    }
    let local = d.get(c"isLocalRequest")?;
    if callable(local)? {
        ports.set(c"isLocal", local)?;
    }
    call(root(s)?, c"mountHost", &[app, ports])?;
    call(mounted, c"add", &[app])?;
    Ok(app)
}

fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    if d.nullish()? || !object(d)? {
        return Err(p.type_error("[session-git] dependencies are required"));
    }
    for k in [
        c"records",
        c"directories",
        c"terminalSessions",
        c"chatSessions",
    ] {
        let owner = d.get(k)?;
        if !callable(owner.optional(c"get")?)?
            || !callable(owner.optional(c"has")?)?
            || (k == c"records" && !callable(owner.optional(c"values")?)?)
        {
            return Err(p.type_error(&format!(
                "[session-git] {} must be map-like",
                k.to_string_lossy()
            )));
        }
    }
    for k in [
        c"gitWorktreeMergeState",
        c"gitBaseBranch",
        c"gitRunQueued",
        c"gitMergeBack",
        c"gitSyncFromBase",
        c"gitRebaseResolve",
        c"appendEvent",
        c"workspaceBroadcast",
        c"existsSync",
        c"now",
        c"random",
        c"asyncHandler",
        c"readFile",
    ] {
        if !callable(d.get(k)?)? {
            return Err(p.type_error(&format!(
                "[session-git] {} must be a function",
                k.to_string_lossy()
            )));
        }
    }
    if !callable(d.get(c"logger")?.optional(c"log")?)?
        || !callable(d.get(c"logger")?.optional(c"warn")?)?
    {
        return Err(p.type_error("[session-git] logger must expose log() and warn()"));
    }
    let s = fields(
        p,
        &[
            ("deps", d),
            ("ports", p),
            ("cache", map(p)?),
            ("pending", map(p)?),
            ("active", set(p)?),
            ("queue", array(p)?),
            ("inflight", set(p)?),
            ("mounted", p.global()?.get(c"WeakSet")?.construct(&[])?),
        ],
    )?;
    for (key, input) in [(c"ttl", c"cacheTtlMs"), (c"jitter", c"cacheJitterMs")] {
        let v = d
            .get(input)?
            .number_value()?
            .filter(|x| x.is_finite() && *x >= 0.)
            .unwrap_or(30000.);
        s.set(key, num(s, v)?)?;
    }
    let max = d.get(c"maxRefreshConcurrency")?;
    let limit = if call(p.global()?.get(c"Number")?, c"isSafeInteger", &[max])?.is_true()?
        && max.number()? > 0.
    {
        max
    } else {
        num(p, 2.)?
    };
    s.set(c"limit", limit)?;
    defaulted_methods(
        s,
        &[
            ("mountRoutes", 1, 1, mount),
            ("mergeStateCached", 2, 3, cache::cached),
            ("isWorktreeActive", 1, 1, busy),
            ("autoCommitTurn", 1, 1, auto::run),
        ],
    )?
    .freeze()
}

#[napi]
pub fn session_git_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let loading = parse(text(p, &git::loading_merge_state().to_string())?)?.freeze()?;
    p.set(c"loading", loading)?;
    let api = methods(
        p,
        &[
            ("createSessionGitRuntime", 1, create),
            ("parseCommitFiles", 1, |p, a| {
                parse(text(
                    p,
                    &git::parse_commit_files(&fold_string(fallback(a[0], "".into())?)?).to_string(),
                )?)
            }),
            ("parseDiffFiles", 2, |p, a| {
                parse(text(
                    p,
                    &git::parse_diff_files(
                        &fold_string(fallback(a[0], "".into())?)?,
                        &fold_string(fallback(a[1], "".into())?)?,
                    )
                    .to_string(),
                )?)
            }),
        ],
    )?;
    api.set(c"LOADING_MERGE_STATE", loading)?;
    Ok(api.freeze()?.raw())
}
