use super::*;
use crate::task_first_migration::{
    adopt_range_with_planner, index_plan_with_planner, promote as promote_task,
    RustTaskFirstPlanner,
};

fn perf(p: L<'_>) -> Result<L<'_>> {
    call(p.global()?.get(c"performance")?, c"now", &[])
}
fn yield_tick(f: L<'_>, step: for<'b> fn(L<'b>, L<'b>) -> Result<L<'b>>) -> Result<L<'_>> {
    let promise = f
        .global()?
        .get(c"Promise")?
        .construct(&[function(f, "", 2, 2, |f, a| {
            f.global()?.get(c"setImmediate")?.call_plain(&[a[0]])?;
            undef(f)
        })?])?;
    then(promise, f, step)
}
fn owner(f: L<'_>) -> Result<L<'_>> {
    f.get(c"owner")
}
fn opt_string(v: L<'_>) -> Result<Option<String>> {
    Ok(v.string()?.map(|s| s.to_string_lossy()))
}
fn is_deleted<'a>(f: L<'a>, id: L<'a>) -> Result<bool> {
    let planner = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?;
    if planner.inner.borrow().bulk_deleted() {
        return Ok(opt_string(id)?
            .as_deref()
            .is_some_and(|s| planner.inner.borrow().is_deleted_bulk(s)));
    }
    let ports = owner(f)?.get(c"ports")?;
    let fun = ports.get(c"isDeletedTask")?;
    if fun.nullish()? {
        Ok(false)
    } else {
        fun.call(ports, &[id])?.truthy()
    }
}
fn deleted_result<'a>(f: L<'a>, found: L<'a>) -> Result<L<'a>> {
    let valid = found.is_array()?;
    if valid {
        let planner = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?;
        found.for_each(|id| {
            if let Some(s) = opt_string(id)? {
                planner.inner.borrow_mut().add_deleted(s);
            }
            Ok(())
        })?;
    }
    flag(f, valid)
}
fn load_deleted<'a>(f: L<'a>, ids: L<'a>) -> Result<L<'a>> {
    let bulk = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?
        .inner
        .borrow()
        .bulk_deleted();
    if !bulk {
        return resolve(flag(f, false)?);
    }
    let attempt = async_result(f, || {
        then(
            call(owner(f)?.get(c"ports")?, c"deletedAmong", &[ids])?,
            f,
            deleted_result,
        )
    })?;
    caught(attempt, f, |f, _| flag(f, false))
}
fn warmed<'a>(f: L<'a>, _: L<'a>) -> Result<L<'a>> {
    let store = owner(f)?.get(c"store")?;
    let all = map(f)?;
    let bulk = callable(owner(f)?.get(c"ports")?.get(c"deletedAmong")?)?;
    let planner_live = RustTaskFirstPlanner::create(f, bulk)?;
    let planner = RustTaskFirstPlanner::from_live(planner_live)?;
    call(store, c"cachedList", &[text(f, "task")?])?.for_each(|task| {
        let id = task.get(c"id")?;
        call(all, c"set", &[id, task])?;
        if let Some(id_str) = opt_string(id)? {
            let session_str = opt_string(task.optional(c"sessionId")?)?;
            let task_first = task.optional(c"taskFirst")?.truthy()?;
            planner
                .inner
                .borrow_mut()
                .register_task(id_str, session_str, task_first);
        }
        Ok(())
    })?;
    call(store, c"cachedEntries", &[text(f, "task-first:indexed")?])?.for_each(|pair| {
        if let Some(id_str) = opt_string(at(pair, 0)?)? {
            planner.inner.borrow_mut().register_indexed(id_str);
        }
        Ok(())
    })?;
    let input = f.get(c"records")?;
    let rows = if input.is_array()? {
        input
    } else {
        list(input)?
    };
    for (key, value) in [(c"all", all), (c"planner", planner_live), (c"rows", rows)] {
        f.set(key, value)?;
    }
    let bound = array(f)?;
    rows.for_each(|record| {
        push(bound, record.optional(c"taskBoundTaskId")?)?;
        let known_id = opt_string(record.optional(c"id")?)?
            .as_deref()
            .and_then(|sid| planner.inner.borrow().known_task(sid).map(|m| m.id.clone()));
        let known_val = match known_id {
            Some(id) => text(f, &id)?,
            None => undef(f)?,
        };
        push(bound, known_val)
    })?;
    then(load_deleted(f, bound)?, f, |f, bulk| {
        let planner = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?;
        planner.inner.borrow_mut().set_bulk_deleted(bulk.truthy()?);
        adopt_chunk(f, undef(f)?)
    })
}
fn adopt_chunk<'a>(f: L<'a>, _: L<'a>) -> Result<L<'a>> {
    let rows = f.get(c"rows")?;
    let total = len(rows)? as usize;
    let mut i = f.get(c"offset")?.number()? as usize;
    if i < total {
        let start = perf(f)?.number()?;
        while i < total {
            let next = (i + 32).min(total);
            adopt_range_with_planner(
                owner(f)?,
                f.get(c"planner")?,
                rows,
                i,
                next,
                f.get(c"all")?,
                f.get(c"errors")?,
            )?;
            i = next;
            if i < total && perf(f)?.number()? - start >= 4. {
                f.set(c"offset", num(f, i as f64)?)?;
                return yield_tick(f, adopt_chunk);
            }
        }
        f.set(c"offset", num(f, i as f64)?)?;
    }
    let bulk = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?
        .inner
        .borrow()
        .bulk_deleted();
    if bulk {
        then(
            load_deleted(f, list(call(f.get(c"all")?, c"keys", &[])?)?)?,
            f,
            begin_index,
        )
    } else {
        begin_index(f, flag(f, false)?)
    }
}
fn begin_index<'a>(f: L<'a>, bulk: L<'a>) -> Result<L<'a>> {
    let planner = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?;
    planner.inner.borrow_mut().set_bulk_deleted(bulk.truthy()?);
    f.set(c"iterator", call(f.get(c"all")?, c"values", &[])?)?;
    f.set(c"chunkStart", perf(f)?)?;
    index_next(f)
}
fn index_error<'a>(f: L<'a>, error: L<'a>) -> Result<L<'a>> {
    push(
        f.get(c"errors")?,
        fields(
            f,
            &[
                ("taskId", f.get(c"original")?.get(c"id")?),
                (
                    "code",
                    or(error.get(c"code")?, text(f, "task_migration_failed")?)?,
                ),
            ],
        )?,
    )?;
    undef(f)
}
fn indexed<'a>(f: L<'a>, result: L<'a>) -> Result<L<'a>> {
    if !result.optional(c"ok")?.truthy()? {
        let error = f.global()?.get(c"Error")?.construct(&[])?;
        error.set(
            c"code",
            or(result.optional(c"error")?, text(f, "task_index_failed")?)?,
        )?;
        return Err(error.throw_error());
    }
    let task = f.get(c"task")?;
    let task_id = task.get(c"id")?;
    call(
        owner(f)?.get(c"store")?,
        c"set",
        &[
            text(f, "task-first:indexed")?,
            task_id,
            fields(
                f,
                &[
                    ("taskId", task_id),
                    ("sessionId", task.get(c"sessionId")?),
                    ("version", num(f, 1.)?),
                ],
            )?,
        ],
    )?;
    if let Some(id_str) = opt_string(task_id)? {
        let planner = RustTaskFirstPlanner::from_live(f.get(c"planner")?)?;
        planner.inner.borrow_mut().register_indexed(id_str);
    }
    push(f.get(c"migrated")?, task_id)?;
    undef(f)
}
fn index_one(f: L<'_>) -> Result<Option<L<'_>>> {
    let original = f.get(c"original")?;
    if is_deleted(f, original.get(c"id")?)? {
        return Ok(None);
    }
    push(f.get(c"tasks")?, original)?;
    let result = (|| {
        let (task, needs_index) = index_plan_with_planner(owner(f)?, f.get(c"planner")?, original)?;
        f.set(c"task", task)?;
        if needs_index {
            let pending = async_result(f, || {
                then(f.get(c"indexTask")?.call_plain(&[task])?, f, indexed)
            })?;
            return Ok(Some(caught(pending, f, index_error)?));
        }
        push(f.get(c"migrated")?, task.get(c"id")?)?;
        Ok(None)
    })();
    match result {
        Ok(v) => Ok(v),
        Err(e) => {
            index_error(f, error_value(f, e)?)?;
            Ok(None)
        }
    }
}
fn index_next(f: L<'_>) -> Result<L<'_>> {
    loop {
        let next = call(f.get(c"iterator")?, c"next", &[])?;
        if next.get(c"done")?.truthy()? {
            return fields(
                f,
                &[
                    ("ok", flag(f, len(f.get(c"errors")?)? == 0)?),
                    ("migrated", f.get(c"migrated")?),
                    ("errors", f.get(c"errors")?),
                    ("tasks", f.get(c"tasks")?),
                ],
            );
        }
        f.set(c"original", next.get(c"value")?)?;
        if perf(f)?.number()? - f.get(c"chunkStart")?.number()? >= 4. {
            return yield_tick(f, |f, _| {
                f.set(c"chunkStart", perf(f)?)?;
                if let Some(pending) = index_one(f)? {
                    then(pending, f, |f, _| index_next(f))
                } else {
                    index_next(f)
                }
            });
        }
        if let Some(pending) = index_one(f)? {
            return then(pending, f, |f, _| index_next(f));
        }
    }
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[(
            "createTaskFirstMigration",
            function(p, "createTaskFirstMigration", 1, 1, |p, a| {
                let deps = a[0];
                let owner_value = fields(
                    p,
                    &[
                        ("store", deps.get(c"store")?),
                        ("roles", deps.get(c"roles")?),
                        ("open", deps.get(c"open")?),
                        ("adopt", deps.get(c"adopt")?),
                        ("ports", deps.get(c"ports")?),
                    ],
                )?;
                let host = fields(
                    p,
                    &[
                        ("ports", p),
                        ("owner", owner_value),
                        ("indexTask", deps.get(c"indexTask")?),
                        ("flight", undef(p)?),
                    ],
                )?;
                fields(
                    p,
                    &[
                        (
                            "promote",
                            function(host, "promote", 1, 1, |f, a| promote_task(owner(f)?, a[0]))?,
                        ),
                        (
                            "migrate",
                            function(host, "migrate", 1, 1, |h, a| {
                                let flight = h.get(c"flight")?;
                                if flight.truthy()? {
                                    return Ok(flight);
                                }
                                let f = fields(
                                    h,
                                    &[
                                        ("ports", h.get(c"ports")?),
                                        ("owner", owner(h)?),
                                        ("indexTask", h.get(c"indexTask")?),
                                        ("records", a[0]),
                                        ("errors", array(h)?),
                                        ("migrated", array(h)?),
                                        ("tasks", array(h)?),
                                        ("offset", num(h, 0.)?),
                                    ],
                                )?;
                                let pending = async_result(h, || {
                                    let store = owner(h)?.get(c"store")?;
                                    let warm = store.get(c"warmMigrationRows")?;
                                    then(
                                        if warm.nullish()? {
                                            undef(h)?
                                        } else {
                                            warm.call(store, &[])?
                                        },
                                        f,
                                        warmed,
                                    )
                                })?;
                                let pending = finally(pending, h, |h| {
                                    h.set(c"flight", null(h)?)?;
                                    undef(h)
                                })?;
                                h.set(c"flight", pending)?;
                                Ok(pending)
                            })?,
                        ),
                    ],
                )
            })?,
        )],
    )
}
