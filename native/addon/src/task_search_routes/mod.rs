//! Live board and index services behind the task-search gateway operations.
mod http;
use crate::event_push_ports::util::*;
use multicc_core::task_routes as rules;
use napi_derive::napi;

fn warn<'a>(p: L<'a>, message: &str, reason: L<'a>) -> Result<()> {
    let logger = p.get(c"logger")?;
    let f = logger.get(c"warn")?;
    if !f.nullish()? {
        f.call(
            logger,
            &[cat(
                p,
                &[text(p, message)?, string(reason.get(c"message")?)?],
            )?],
        )?;
    }
    Ok(())
}
fn envelope<'a>(p: L<'a>, status: i32, body: L<'a>) -> Result<L<'a>> {
    fields(p, &[("status", num(p, status.into())?), ("body", body)])
}
fn unavailable<'a>(p: L<'a>, code: &str) -> Result<L<'a>> {
    envelope(p, 503, fields(p, &[("error", text(p, code)?)])?)
}
fn board_result<'a>(query: L<'a>, results: L<'a>) -> Result<L<'a>> {
    envelope(
        query,
        200,
        fields(
            query,
            &[
                ("ok", flag(query, true)?),
                ("query", query),
                ("count", results.get(c"length")?),
                ("results", results),
            ],
        )?,
    )
}
fn search_board<'a>(s: L<'a>, q: L<'a>) -> Result<L<'a>> {
    let query = q.get(c"query")?;
    let opts = fields(
        q,
        &[
            ("limit", q.get(c"limit")?),
            ("dirId", with_default(q.get(c"dirId")?, null(q)?)?),
            ("dirIds", with_default(q.get(c"dirIds")?, null(q)?)?),
            ("statuses", with_default(q.get(c"statuses")?, null(q)?)?),
            ("minScore", with_default(q.get(c"minScore")?, num(q, 0.)?)?),
        ],
    )?;
    let board = match s.get(c"getBoard")?.call_plain(&[]) {
        Ok(v) => v,
        Err(e) => {
            warn(s, "task_search_board_failed: ", caught_value(s, e)?)?;
            return unavailable(s, "task_board_unavailable");
        }
    };
    let tasks = board.optional(c"tasks")?;
    if !board.truthy()? || !(object(tasks)? || tasks.kind()? == sys::ValueType::napi_null) {
        return unavailable(s, "task_board_unavailable");
    }
    let result = s.catch(|| {
        let found = s.get(c"searchTasks")?.call_plain(&[board, query, opts])?;
        if found.truthy()? && callable(found.get(c"then")?)? {
            let respond = function(query, "respond", 1, 1, |q, a| board_result(q, a[0]))?;
            let fail = function(query, "fail", 0, 0, |q, _| {
                unavailable(q, "task_search_unavailable")
            })?;
            call(found, c"then", &[respond, fail])
        } else {
            board_result(query, found)
        }
    })?;
    match result {
        Some(v) => Ok(v),
        None => unavailable(s, "task_search_unavailable"),
    }
}
fn runtime(p: L<'_>) -> Result<L<'_>> {
    let m = p.get(c"messages")?;
    if callable(m)? {
        m.call_plain(&[])
    } else {
        Ok(m)
    }
}
fn scope(p: L<'_>) -> Result<L<'_>> {
    let rt = match runtime(p) {
        Ok(v) => v,
        Err(e) => {
            warn(p, "message_search_unavailable: ", caught_value(p, e)?)?;
            undef(p)?
        }
    };
    if !callable(rt.optional(c"findMessages")?)? {
        return fields(p, &[("unavailable", flag(p, true)?)]);
    }
    let status = rt.get(c"status")?;
    let warming = if status.nullish()? {
        false
    } else {
        status.call(rt, &[])?.get(c"warming")?.truthy()?
    };
    fields(p, &[("warming", flag(p, warming)?)])
}
fn session_tasks(board: L<'_>) -> Result<L<'_>> {
    let index = map(board)?;
    let tasks = or(board.optional(c"tasks")?, obj(board)?)?;
    values(tasks)?.for_each(|task| {
        let refs = task.optional(c"refs")?;
        if refs.is_array()? {
            refs.for_each(|r| {
                let sid = call(
                    string(or(r.optional(c"sessionId")?, text(r, "")?)?)?,
                    c"trim",
                    &[],
                )?;
                let id = string(or(task.optional(c"id")?, text(task, "")?)?)?;
                if !sid.truthy()? || !id.truthy()? {
                    return Ok(());
                }
                let ids = get(index, sid)?;
                if !ids.truthy()? {
                    put(index, sid, array_of(r, &[id])?)?
                } else if !contains(ids, id)? {
                    push(ids, id)?
                }
                Ok(())
            })?
        }
        Ok(())
    })?;
    Ok(index)
}
fn find<'a>(p: L<'a>, q: L<'a>) -> Result<L<'a>> {
    let lookup = || {
        let rt = runtime(p)?;
        if !callable(rt.optional(c"findMessages")?)? {
            return Err(error_value(p, "message_search_unavailable")?.throw_error());
        }
        let opts = pick(q, &[c"text", c"limit"])?;
        for k in [c"kinds", c"refIds", c"dirId", c"taskId"] {
            let v = q.get(k)?;
            if v.truthy()? {
                opts.set(k, v)?
            }
        }
        let hits = call(rt, c"findMessages", &[opts])?;
        let ids = (|| {
            let b = p.get(c"getBoard")?.call_plain(&[])?;
            session_tasks(b)
        })();
        let ids = match ids {
            Ok(v) => v,
            Err(e) => {
                warn(p, "message_search_board_failed: ", caught_value(p, e)?)?;
                map(p)?
            }
        };
        let present = function(ids, "messageRow", 1, 1, |index, a| {
            let hit = a[0];
            let out = pick(
                hit,
                &[c"sessionId", c"messageId", c"kind", c"updatedAt", c"score"],
            )?;
            let sid = string(or(hit.get(c"sessionId")?, text(hit, "")?)?)?;
            out.set(c"taskIds", or(get(index, sid)?, array(hit)?)?)?;
            out.set(c"snippet", hit.get(c"snippet")?)?;
            Ok(out)
        })?;
        call(hits, c"map", &[present])
    };
    match lookup() {
        Ok(v) => Ok(v),
        Err(e) => {
            warn(p, "message_search_failed: ", caught_value(p, e)?)?;
            let err = error_value(p, "message_search_unavailable")?;
            err.set(c"code", text(p, "message_search_unavailable")?)?;
            err.set(c"status", num(p, 503.)?)?;
            Err(err.throw_error())
        }
    }
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let mut search = opts.get(c"searchTasks")?;
    if search.undefined()? {
        search = ports.get(c"createBackend")?.call_plain(&[])?;
    }
    let board = opts.get(c"getBoard")?;
    if !callable(board)? {
        return Err(ports.type_error("task-search routes require a getBoard() port"));
    }
    let p = fields(
        ports,
        &[
            ("getBoard", board),
            (
                "messages",
                with_default(opts.get(c"messages")?, null(opts)?)?,
            ),
            (
                "logger",
                with_default(opts.get(c"logger")?, opts.global()?.get(c"console")?)?,
            ),
            ("searchTasks", search),
        ],
    )?;
    methods(
        p,
        &[
            ("searchBoard", 1, |p, a| search_board(p, a[0])),
            ("messageScope", 0, |p, _| scope(p)),
            ("findMessages", 1, |p, a| find(p, a[0])),
            ("handleSearch", 2, http::board),
            ("handleMessageSearch", 2, http::messages),
        ],
    )
}
#[napi]
pub fn task_search_routes_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            (
                "createTaskSearchRoutes",
                function(p, "createTaskSearchRoutes", 0, 1, create)?,
            ),
            ("MAX_QUERY_CHARS", num(p, rules::MAX_QUERY_CHARS as f64)?),
            ("DEFAULT_LIMIT", num(p, rules::DEFAULT_LIMIT as f64)?),
            ("MAX_LIMIT", num(p, rules::MAX_LIMIT as f64)?),
        ],
    )?
    .raw())
}
