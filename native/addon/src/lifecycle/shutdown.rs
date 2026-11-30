use super::*;

fn remaining(s: L<'_>) -> Result<f64> {
    Ok((s.get(c"deadline")?.number()? - now(s)?.number()?).max(0.))
}
fn register<'a>(s: L<'a>, name: &str, key: &CStr, hook: L<'a>) -> Result<L<'a>> {
    if !callable(hook)? {
        return Err(s.type_error(&format!("{name} requires a function")));
    }
    call(s.get(key)?, c"push", &[hook])?;
    undef(s)
}
fn exit<'a>(s: L<'a>, code: L<'a>) -> Result<L<'a>> {
    let f = s.get(c"exit")?;
    if f.truthy()? {
        f.call_plain(&[code])?;
    } else {
        let p = s.get(c"process")?;
        if callable(p.optional(c"exit")?)? {
            call(p, c"exit", &[code])?;
        }
    }
    undef(s)
}
// Advance only when the preceding hook settles. Hooks can register another
// hook while running, so the live array length must be read on each advance.
fn next<'a>(frame: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = frame.get(c"s")?;
    let i = frame.get(c"index")?.number()? as u32;
    let hooks = frame.get(c"hooks")?;
    if i >= hooks.get(c"length")?.number()? as u32 {
        return undef(s);
    }
    frame.set(c"index", num(s, (i + 1).into())?)?;
    let work = async_result(s, || {
        let hook = hooks.element(i)?;
        if frame.get(c"label")?.is_string("final flush")? {
            let ms = frame.get(c"budget")?.number()?.max(0.);
            let info = fields(
                s,
                &[
                    ("deadline", num(s, now(s)?.number()? + ms)?),
                    ("timeoutMs", num(s, ms)?),
                    ("totalDeadline", s.get(c"deadline")?),
                ],
            )?;
            hook.call_plain(&[info])
        } else {
            hook.call_plain(&[])
        }
    })?;
    let handled = recover(work, frame, |f, a| {
        report(
            f.get(c"s")?.get(c"logger")?,
            c"error",
            &format!(
                "[shutdown] {} error: {}",
                fold_string(f.get(c"label")?)?,
                error_message(a[0])?
            ),
        )?;
        undef(f)
    })?;
    then(handled, frame, next)
}
fn sequence<'a>(s: L<'a>, key: &CStr, label: &str, ms: f64) -> Result<L<'a>> {
    let f = fields(
        s,
        &[
            ("s", s),
            ("hooks", s.get(key)?),
            ("index", num(s, 0.)?),
            ("label", text(s, label)?),
            ("budget", num(s, ms)?),
        ],
    )?;
    async_result(s, || next(f, &mut []))
}
fn budget<'a>(s: L<'a>, work: L<'a>, ms: f64, label: &str) -> Result<L<'a>> {
    if !(ms > 0.) {
        report(
            s.get(c"logger")?,
            c"warn",
            &format!("[shutdown] {label} skipped: no time left in the total budget"),
        )?;
        return resolved(text(s, "expired")?);
    }
    let done = then(work, text(s, "done")?, constant)?;
    let frame = fields(
        s,
        &[("s", s), ("label", text(s, label)?), ("ms", num(s, ms)?)],
    )?;
    then(race_timeout(done, ms)?, frame, |f, a| {
        if a[0].is_string("timeout")? {
            let label = fold_string(f.get(c"label")?)?;
            let ms = f.get(c"ms")?.number()?;
            let msg = if label == "drain" {
                format!("[shutdown] drain grace {ms}ms exceeded — moving on")
            } else {
                format!("[shutdown] {label} exceeded {}ms — moving on", ms.round())
            };
            report(f.get(c"s")?.get(c"logger")?, c"warn", &msg)?;
        }
        Ok(a[0])
    })
}
fn drains<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let drains = s.get(c"drains")?;
    let count = drains.get(c"length")?.number()? as u32;
    if count == 0 {
        return undef(s);
    }
    let available = remaining(s)?
        - s.get(c"finalFlushReserveMs")?.number()?
        - s.get(c"closerReserveMs")?.number()?;
    let ms = s.get(c"graceMs")?.number()?.min(available).max(0.);
    if ms <= 0. {
        report(
            s.get(c"logger")?,
            c"warn",
            "[shutdown] drain skipped: no time left in the total budget",
        )?;
        return undef(s);
    }
    let deadline = num(s, now(s)?.number()? + ms)?;
    let group = array(s)?;
    for i in 0..count {
        let args = fields(
            s,
            &[
                ("deadline", deadline),
                ("graceMs", num(s, ms)?),
                ("totalDeadline", s.get(c"deadline")?),
            ],
        )?;
        group.set_element(
            i,
            async_result(s, || drains.element(i)?.call_plain(&[args]))?,
        )?;
    }
    budget(s, promise(s, c"allSettled", group)?, ms, "drain")
}
fn run<'a>(s: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if s.get(c"started")?.truthy()? {
        return undef(s);
    }
    let o = default_object(options)?;
    let reason = with_default(o.get(c"reason")?, text(s, "unknown")?)?;
    let grace = with_default(o.get(c"graceMs")?, num(s, 60000.)?)?;
    let code = with_default(o.get(c"exitCode")?, num(s, 0.)?)?;
    let total = s.get(c"totalBudgetMs")?;
    let value = with_default(o.get(c"budgetMs")?, total)?.number_value()?;
    s.set(c"started", flag(s, true)?)?;
    let end = now(s)?.number()?
        + match value {
            Some(n) if n.is_finite() => n.max(0.),
            _ => total.number()?,
        };
    s.set(c"deadline", num(s, end)?)?;
    s.set(c"reason", reason)?;
    s.set(c"graceMs", grace)?;
    s.set(c"exitCode", code)?;
    report(
        s.get(c"logger")?,
        c"log",
        &format!(
            "[shutdown] starting ({}); grace {}ms, total budget {}ms",
            fold_string(reason)?,
            fold_string(grace)?,
            remaining(s)?.round()
        ),
    )?;
    let checkpoints = sequence(s, c"checkpoints", "checkpoint", 0.)?;
    let ms = remaining(s)?
        - s.get(c"finalFlushReserveMs")?.number()?
        - s.get(c"closerReserveMs")?.number()?;
    let work = budget(s, checkpoints, ms, "checkpoints")?;
    let work = then(work, s, drains)?;
    let work = then(work, s, |s, _| {
        if !s.get(c"finalFlushes")?.get(c"length")?.truthy()? {
            return undef(s);
        }
        let ms = remaining(s)? - s.get(c"closerReserveMs")?.number()?;
        budget(
            s,
            sequence(s, c"finalFlushes", "final flush", ms)?,
            ms,
            "final flush",
        )
    })?;
    let work = then(work, s, |s, _| {
        let work = sequence(s, c"closers", "closer", 0.)?;
        budget(s, work, remaining(s)?, "closers")
    })?;
    then(work, s, |s, _| {
        report(
            s.get(c"logger")?,
            c"log",
            &format!("[shutdown] done ({})", fold_string(s.get(c"reason")?)?),
        )?;
        exit(s, s.get(c"exitCode")?)
    })
}
fn signals<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let signals = with_default(
        o.get(c"signals")?,
        list(s, &[text(s, "SIGINT")?, text(s, "SIGTERM")?])?,
    )?;
    signals.for_each(|sig| {
        let options = fields(s, &[("reason", sig), ("graceMs", o.get(c"graceMs")?)])?;
        let f = fields(s, &[("s", s), ("options", options)])?;
        let handler = function(f, "", 0, 0, |f, _| {
            let s = f.get(c"s")?;
            let work = async_result(s, || run(s, f.get(c"options")?))?;
            recover(work, s, |s, a| {
                report(
                    s.get(c"logger")?,
                    c"error",
                    &format!("[shutdown] driver error: {}", error_message(a[0])?),
                )?;
                exit(s, num(s, 1.)?)
            })?;
            undef(s)
        })?;
        call(s.get(c"process")?, c"on", &[sig, handler])?;
        Ok(())
    })?;
    undef(s)
}
pub(super) fn coordinator(o: L<'_>) -> Result<L<'_>> {
    let o = default_object(o)?;
    let g = o.global()?;
    let s = fields(
        o,
        &[
            (
                "logger",
                with_default(o.get(c"logger")?, g.get(c"console")?)?,
            ),
            (
                "now",
                with_default(o.get(c"now")?, g.get(c"Date")?.get(c"now")?)?,
            ),
            ("exit", o.get(c"exit")?),
            (
                "process",
                with_default(o.get(c"process")?, g.get(c"process")?)?,
            ),
            ("started", flag(o, false)?),
        ],
    )?;
    for (key, ms) in [
        (c"totalBudgetMs", 70000.),
        (c"finalFlushReserveMs", 10000.),
        (c"closerReserveMs", 5000.),
    ] {
        s.set(key, with_default(o.get(key)?, num(o, ms)?)?)?;
    }
    for k in [c"checkpoints", c"drains", c"finalFlushes", c"closers"] {
        s.set(k, array(s)?)?;
    }
    defaulted_methods(
        s,
        &[
            ("ready", 0, 0, |s, _| flag(s, !s.get(c"started")?.truthy()?)),
            ("isShuttingDown", 0, 0, |s, _| s.get(c"started")),
            ("onCheckpoint", 1, 1, |s, a| {
                register(s, "onCheckpoint", c"checkpoints", a[0])
            }),
            ("onDrain", 1, 1, |s, a| {
                register(s, "onDrain", c"drains", a[0])
            }),
            ("onFinalFlush", 1, 1, |s, a| {
                register(s, "onFinalFlush", c"finalFlushes", a[0])
            }),
            ("onClose", 1, 1, |s, a| {
                register(s, "onClose", c"closers", a[0])
            }),
            ("shutdown", 0, 1, |s, a| async_result(s, || run(s, a[0]))),
            ("installSignalHandlers", 0, 1, signals),
        ],
    )
}
pub(super) fn create<'a>(_: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    coordinator(a[0])
}
