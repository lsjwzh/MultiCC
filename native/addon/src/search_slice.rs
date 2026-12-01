//! Cooperative, single-threaded generator scheduler. The owner object keeps
//! jobs and callbacks visible to V8's cycle collector. No Rust borrow across a
//! callback is exclusive: a generator can enqueue, stop or clear its own queue.
use crate::host_api::{default_object, num, undef, with_default};
use crate::{
    host_methods::{call, function},
    js_live::{fields, LiveValue as L},
};
use multicc_core::js::JsValue as V;
use napi::{bindgen_prelude::Unknown, sys, Env, Result};
use napi_derive::napi;
use std::{cell::Cell, rc::Rc};

struct Schedule {
    budget: f64,
    share: f64,
    stopped: Cell<bool>,
    scheduled: Cell<bool>,
    slices: Cell<f64>,
}

fn fallback(n: f64, default: f64) -> f64 {
    if n == 0.0 || n.is_nan() {
        default
    } else {
        n
    }
}

impl Schedule {
    fn defer(&self, owner: L<'_>, delay: f64) -> Result<()> {
        self.scheduled.set(true);
        call(
            owner,
            c"defer",
            &[owner.get(c"tick")?, owner.from_value(&V::Number(delay))?],
        )?;
        Ok(())
    }

    fn tick(&self, owner: L<'_>) -> Result<()> {
        self.scheduled.set(false);
        if self.stopped.get() {
            return Ok(());
        }
        self.slices.set(self.slices.get() + 1.0);
        let began = call(owner, c"now", &[])?;
        let queue = owner.get(c"queue")?;
        while queue.get(c"length")?.truthy()? {
            let job = queue.element(0)?;
            let step = match call(owner, c"next", &[job]) {
                Ok(step) => step,
                Err(error) => {
                    let reason = owner.exception_value()?.ok_or(error)?;
                    call(queue, c"shift", &[])?;
                    owner.catch(|| call(owner, c"failed", &[job, reason]))?;
                    continue;
                }
            };
            if call(owner, c"done", &[step])?.truthy()? {
                call(queue, c"shift", &[])?;
                owner.catch(|| call(owner, c"complete", &[job, step]))?;
            }
            if call(
                owner,
                c"expired",
                &[began, owner.from_value(&V::Number(self.budget))?],
            )?
            .truthy()?
            {
                break;
            }
        }
        if queue.get(c"length")?.truthy()? && !self.stopped.get() {
            // Observable if the injected clock throws or reenters the runner.
            self.scheduled.set(true);
            let worked = call(owner, c"elapsed", &[began])?;
            let delay = if self.share >= 1.0 {
                0.0
            } else {
                let ms = call(owner, c"numericWork", &[worked])?.number()?;
                (ms * (1.0 - self.share) / self.share)
                    .ceil()
                    .clamp(1.0, 500.0)
            };
            // Reentrant clock calls may have cleared scheduled since the write.
            call(
                owner,
                c"defer",
                &[owner.get(c"tick")?, owner.from_value(&V::Number(delay))?],
            )?;
        }
        Ok(())
    }
}

#[napi]
pub fn search_slice_runner(
    env: Env,
    host: Unknown<'_>,
    slice_ms: f64,
    duty: f64,
) -> Result<sys::napi_value> {
    Ok(create_state(L::new(&env, host), slice_ms, duty)?.raw())
}

fn create_state(owner: L<'_>, slice_ms: f64, duty: f64) -> Result<L<'_>> {
    owner.set(c"queue", owner.from_value(&V::Array(vec![]))?)?;
    let schedule = Rc::new(Schedule {
        budget: fallback(slice_ms, 8.0).max(1.0),
        share: fallback(duty, 0.1).clamp(0.01, 1.0),
        stopped: Cell::new(false),
        scheduled: Cell::new(false),
        slices: Cell::new(0.0),
    });
    let state = schedule.clone();
    owner.set(
        c"tick",
        function(owner, "tick", 0, 0, move |owner, _| {
            state.tick(owner)?;
            owner.from_value(&V::Undefined)
        })?,
    )?;
    let state = schedule.clone();
    let enqueue = function(owner, "enqueue", 2, 2, move |owner, args| {
        let queue = owner.get(c"queue")?;
        call(
            queue,
            if args[1].truthy()? {
                c"unshift"
            } else {
                c"push"
            },
            &[args[0]],
        )?;
        if !state.scheduled.get() && !state.stopped.get() && queue.get(c"length")?.truthy()? {
            state.defer(owner, 0.0)?;
        }
        Ok(args[0])
    })?;
    let clear = function(owner, "clear", 0, 0, |owner, _| {
        owner
            .get(c"queue")?
            .assign(c"length", owner.from_value(&V::Number(0.0))?)?;
        owner.from_value(&V::Undefined)
    })?;
    let state = schedule.clone();
    let stop = function(owner, "stop", 0, 0, move |owner, _| {
        state.stopped.set(true);
        owner
            .get(c"queue")?
            .assign(c"length", owner.from_value(&V::Number(0.0))?)?;
        owner.from_value(&V::Undefined)
    })?;
    let pending = function(owner, "pending", 0, 0, |owner, _| {
        owner.get(c"queue")?.get(c"length")
    })?;
    let stats = function(owner, "stats", 0, 0, move |owner, _| {
        fields(
            owner,
            &[
                (
                    "slices",
                    owner.from_value(&V::Number(schedule.slices.get()))?,
                ),
                ("queued", owner.get(c"queue")?.get(c"length")?),
                (
                    "scheduled",
                    owner.from_value(&V::Bool(schedule.scheduled.get()))?,
                ),
            ],
        )
    })?;
    Ok(fields(
        owner,
        &[
            ("enqueue", enqueue),
            ("clear", clear),
            ("stop", stop),
            ("pending", pending),
            ("stats", stats),
        ],
    )?)
}

// Public construction stays with the scheduler. Host ports only implement V8
// numeric operators (including BigInt and thrown coercions) and Node timers.
fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    let now = options.get(c"now")?;
    let now = if now.undefined()? {
        ports.global()?.get(c"Date")?.get(c"now")?
    } else {
        now
    };
    let defer = with_default(options.get(c"defer")?, ports.get(c"defer")?)?;
    let slice_ms = with_default(options.get(c"sliceMs")?, num(ports, 8.)?)?;
    let duty = with_default(options.get(c"duty")?, num(ports, 0.1)?)?;
    let number = ports.global()?.get(c"Number")?;
    let budget = number.call_plain(&[slice_ms])?.number()?;
    let share = number.call_plain(&[duty])?.number()?;
    let owner = fields(
        ports,
        &[("clock", now), ("dispatch", defer), ("ports", ports)],
    )?;
    for (key, value) in [
        (
            c"now",
            function(owner, "now", 0, 0, |o, _| o.get(c"clock")?.call_plain(&[]))?,
        ),
        (
            c"defer",
            function(owner, "defer", 2, 2, |o, a| {
                o.get(c"dispatch")?.call_plain(a)
            })?,
        ),
        (
            c"next",
            function(owner, "next", 1, 1, |_, a| {
                call(a[0].get(c"gen")?, c"next", &[])
            })?,
        ),
        (
            c"done",
            function(owner, "done", 1, 1, |_, a| a[0].get(c"done"))?,
        ),
        (
            c"failed",
            function(owner, "failed", 2, 2, |_, a| {
                call(a[0], c"onError", &[a[1]])
            })?,
        ),
        (
            c"complete",
            function(owner, "complete", 2, 2, |_, a| {
                // Resolve the callback before the value accessor, as in job.onDone(step.value).
                let callback = a[0].get(c"onDone")?;
                callback.call(a[0], &[a[1].get(c"value")?])
            })?,
        ),
        (
            c"expired",
            function(owner, "expired", 2, 2, |o, a| {
                let current = o.get(c"clock")?.call_plain(&[])?;
                call(o.get(c"ports")?, c"expired", &[current, a[0], a[1]])
            })?,
        ),
        (
            c"elapsed",
            function(owner, "elapsed", 1, 1, |o, a| {
                let current = o.get(c"clock")?.call_plain(&[])?;
                call(o.get(c"ports")?, c"elapsed", &[current, a[0]])
            })?,
        ),
        (c"numericWork", ports.get(c"numericWork")?),
    ] {
        owner.set(key, value)?;
    }
    let api = create_state(owner, budget, share)?;
    let enqueue = api.get(c"enqueue")?;
    api.set(
        c"enqueue",
        function(enqueue, "enqueue", 1, 2, |enqueue, a| {
            let options = default_object(a[1])?;
            let front = with_default(options.get(c"front")?, enqueue.from_value(&V::Bool(false))?)?;
            let done = options.get(c"onDone")?;
            let done = if done.undefined()? {
                function(enqueue, "onDone", 0, 0, |o, _| undef(o))?
            } else {
                done
            };
            let error = options.get(c"onError")?;
            let error = if error.undefined()? {
                function(enqueue, "onError", 0, 0, |o, _| undef(o))?
            } else {
                error
            };
            let job = fields(
                enqueue,
                &[("gen", a[0]), ("onDone", done), ("onError", error)],
            )?;
            enqueue.call_plain(&[job, front])
        })?,
    )?;
    call(ports.global()?.get(c"Object")?, c"freeze", &[api])
}

#[napi]
pub fn search_slice_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            (
                "createSliceRunner",
                function(p, "createSliceRunner", 0, 1, |p, a| create(p, a[0]))?,
            ),
            ("DEFAULT_SLICE_MS", num(p, 8.)?),
            ("DEFAULT_DUTY", num(p, 0.1)?),
            ("MAX_PAUSE_MS", num(p, 500.)?),
        ],
    )?
    .raw())
}
