use crate::{js_live::spread, route_response::*};
use multicc_core::task_first_migration::{
    is_record_eligible, RecordMigrationFields, TaskFirstPlanner,
};
use napi::bindgen_prelude::{ClassInstance, FromNapiValue, ToNapiValue};
use napi_derive::napi;
use std::cell::RefCell;

fn opt_string(value: L<'_>) -> Result<Option<String>> {
    Ok(value.string()?.map(|s| s.to_string_lossy()))
}

fn record_eligible_live(r: L<'_>) -> Result<bool> {
    let kind = opt_string(crate::js_iteration::read(r, c"kind")?)?;
    let record_type = opt_string(r.get(c"type")?)?;
    let fields = RecordMigrationFields {
        id: None,
        kind: kind.as_deref(),
        record_type: record_type.as_deref(),
        task_bound_task_id: None,
        task_execution_slot: r.get(c"taskExecutionSlot")?.truthy()?,
        experimental_mode: r.get(c"experimentalMode")?.truthy()?,
    };
    Ok(is_record_eligible(&fields))
}

pub(crate) fn promote<'a>(p: L<'a>, task: L<'a>) -> Result<L<'a>> {
    let store = p.get(c"store")?;
    if !crate::js_iteration::read(task, c"taskFirst")?.truthy()? {
        let id = task.get(c"id")?;
        let value = spread(task)?;
        value.define_key(text(p, "taskFirst")?, flag(p, true)?)?;
        call(store, c"set", &[text(p, "task")?, id, value])?;
    }
    call(p.get(c"roles")?, c"snapshot", &[task.get(c"id")?])?;
    call(store, c"get", &[text(p, "task")?, task.get(c"id")?])
}

/// Native owner for a single `migrateTaskSessions` run backed by pure-Rust
/// `multicc_core::task_first_migration::TaskFirstPlanner` (replaces V8
/// `known` Map, `indexed` Set, and `deleted` Set).
#[napi]
pub struct RustTaskFirstPlanner {
    pub(crate) inner: RefCell<TaskFirstPlanner>,
}

impl RustTaskFirstPlanner {
    pub(crate) fn create<'a>(anchor: L<'a>, bulk: bool) -> Result<L<'a>> {
        let instance = Self {
            inner: RefCell::new(TaskFirstPlanner::new(bulk)),
        };
        let raw = unsafe { Self::to_napi_value(anchor.env(), instance)? };
        Ok(L::from_raw(anchor.env(), raw))
    }

    pub(crate) fn from_live<'a>(value: L<'a>) -> Result<ClassInstance<'a, Self>> {
        unsafe { ClassInstance::from_napi_value(value.env(), value.raw()) }
    }
}

pub(crate) fn adopt_range_with_planner<'a>(
    owner: L<'a>,
    planner_live: L<'a>,
    rows: L<'a>,
    start: usize,
    end: usize,
    all: L<'a>,
    errors: L<'a>,
) -> Result<()> {
    let planner = RustTaskFirstPlanner::from_live(planner_live)?;
    let ports = owner.get(c"ports")?;
    let directory = ports.get(c"getDirectory")?;
    let is_deleted_port = ports.get(c"isDeletedTask")?;
    for idx in start..end {
        let r = rows.element(idx as u32)?;
        if !record_eligible_live(r)? {
            continue;
        }
        if directory.nullish()? || !directory.call(ports, &[r.get(c"dirId")?])?.truthy()? {
            continue;
        }
        let sid = opt_string(r.get(c"id")?)?;
        let bound_val = r.get(c"taskBoundTaskId")?;
        let bound_id = opt_string(bound_val)?;
        let (bulk, known_id, already_migrated) = {
            let guard = planner.inner.borrow();
            let known_id = sid
                .as_deref()
                .and_then(|s| guard.known_task(s))
                .map(|m| m.id.clone());
            let already = sid
                .as_deref()
                .is_some_and(|s| guard.is_session_already_migrated(s));
            (guard.bulk_deleted(), known_id, already)
        };
        let deleted = if bulk {
            let guard = planner.inner.borrow();
            bound_id
                .as_deref()
                .is_some_and(|id| guard.is_deleted_bulk(id))
                || known_id
                    .as_deref()
                    .is_some_and(|id| guard.is_deleted_bulk(id))
        } else if is_deleted_port.nullish()? {
            false
        } else {
            let bound_del = is_deleted_port.call(ports, &[bound_val])?.truthy()?;
            if bound_del {
                true
            } else {
                let known_val = match known_id.as_deref() {
                    Some(id) => text(owner, id)?,
                    None => owner.from_value(&V::Undefined)?,
                };
                is_deleted_port.call(ports, &[known_val])?.truthy()?
            }
        };
        if deleted || already_migrated {
            continue;
        }
        let result: Result<()> = (|| {
            let opened = owner.get(c"open")?.call_plain(&[r.get(c"id")?])?;
            let task = owner
                .get(c"adopt")?
                .call_plain(&[opened.get(c"id")?, r.get(c"id")?])?;
            let promoted = promote(owner, task)?;
            call(all, c"set", &[task.get(c"id")?, promoted])?;
            Ok(())
        })();
        if let Err(error) = result {
            let cause = owner.exception_value()?.ok_or(error)?;
            call(
                errors,
                c"push",
                &[fields(
                    owner,
                    &[
                        ("sessionId", r.get(c"id")?),
                        (
                            "code",
                            fallback(cause.get(c"code")?, "task_migration_failed".into())?,
                        ),
                    ],
                )?],
            )?;
        }
    }
    Ok(())
}

pub(crate) fn index_plan_with_planner<'a>(
    owner: L<'a>,
    planner_live: L<'a>,
    original: L<'a>,
) -> Result<(L<'a>, bool)> {
    let planner = RustTaskFirstPlanner::from_live(planner_live)?;
    let orig_id = opt_string(original.get(c"id")?)?;
    let orig_task_first = original.get(c"taskFirst")?.truthy()?;
    let promoted = orig_id.as_deref().is_some_and(|id| {
        planner
            .inner
            .borrow()
            .is_task_already_promoted_and_indexed(id, orig_task_first)
    });
    let task = if promoted {
        original
    } else {
        promote(owner, original)?
    };
    let task_id = opt_string(task.get(c"id")?)?;
    let needs_index = task_id.as_deref().is_some_and(|id| {
        planner
            .inner
            .borrow()
            .should_index_after_promote(promoted, id)
    });
    Ok((task, needs_index))
}

#[napi]
pub fn task_first_promote(
    env: Env,
    ports: Unknown<'_>,
    task: Unknown<'_>,
) -> Result<sys::napi_value> {
    Ok(promote(L::new(&env, ports), L::new(&env, task))?.raw())
}
#[napi]
pub fn task_first_adopt(
    env: Env,
    owner: Unknown<'_>,
    list: Unknown<'_>,
    all: Unknown<'_>,
    known: Unknown<'_>,
    indexed: Unknown<'_>,
    deleted: Unknown<'_>,
    errors: Unknown<'_>,
) -> Result<()> {
    let p = L::new(&env, owner);
    let all = L::new(&env, all);
    let known = L::new(&env, known);
    let indexed = L::new(&env, indexed);
    let deleted = L::new(&env, deleted);
    let errors = L::new(&env, errors);
    L::new(&env, list).for_each(|r| {
        if !record_eligible_live(r)? {
            return Ok(());
        }
        let ports = p.get(c"ports")?;
        let directory = ports.get(c"getDirectory")?;
        if directory.nullish()? || !directory.call(ports, &[r.get(c"dirId")?])?.truthy()? {
            return Ok(());
        }
        let lookup = || call(known, c"get", &[r.get(c"id")?]);
        if deleted
            .call_plain(&[r.get(c"taskBoundTaskId")?])?
            .truthy()?
            || deleted
                .call_plain(&[lookup()?.optional(c"id")?])?
                .truthy()?
        {
            return Ok(());
        }
        if lookup()?.optional(c"taskFirst")?.truthy()?
            && call(indexed, c"has", &[lookup()?.get(c"id")?])?.truthy()?
        {
            return Ok(());
        }
        let result = (|| {
            let owner = p.get(c"open")?.call_plain(&[r.get(c"id")?])?;
            let task = p
                .get(c"adopt")?
                .call_plain(&[owner.get(c"id")?, r.get(c"id")?])?;
            call(all, c"set", &[task.get(c"id")?, promote(p, task)?])
        })();
        if let Err(error) = result {
            let cause = p.exception_value()?.ok_or(error)?;
            call(
                errors,
                c"push",
                &[fields(
                    p,
                    &[
                        ("sessionId", r.get(c"id")?),
                        (
                            "code",
                            fallback(cause.get(c"code")?, "task_migration_failed".into())?,
                        ),
                    ],
                )?],
            )?;
        }
        Ok(())
    })
}
#[napi]
pub fn task_first_index_plan(
    env: Env,
    owner: Unknown<'_>,
    original: Unknown<'_>,
    indexed: Unknown<'_>,
) -> Result<sys::napi_value> {
    let p = L::new(&env, owner);
    let original = L::new(&env, original);
    let indexed = L::new(&env, indexed);
    let promoted = original.get(c"taskFirst")?.truthy()?
        && call(indexed, c"has", &[original.get(c"id")?])?.truthy()?;
    let task = if promoted {
        original
    } else {
        promote(p, original)?
    };
    Ok(fields(
        p,
        &[
            ("task", task),
            (
                "index",
                flag(
                    p,
                    !promoted && !call(indexed, c"has", &[task.get(c"id")?])?.truthy()?,
                )?,
            ),
        ],
    )?
    .raw())
}
