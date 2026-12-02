//! Async iteration without eval or copied JavaScript control flow.
use super::*;
pub(super) fn open(value: L<'_>) -> Result<L<'_>> {
    let symbol = value.global()?.get(c"Symbol")?;
    let method = value.get_key(symbol.get(c"asyncIterator")?)?;
    let (iterator, sync) = if method.nullish()? {
        (
            value.get_key(symbol.get(c"iterator")?)?.call(value, &[])?,
            true,
        )
    } else {
        (method.call(value, &[])?, false)
    };
    if !object(iterator)? && !callable(iterator)? {
        return Err(value.type_error("Iterator is not an object"));
    }
    fields(
        value,
        &[
            ("iterator", iterator),
            ("sync", flag(value, sync)?),
            ("next", iterator.get(c"next")?),
        ],
    )
}
fn result<'a>(p: L<'a>, value: L<'a>, done: bool) -> Result<L<'a>> {
    fields(p, &[("value", value), ("done", flag(p, done)?)])
}
pub(super) fn next<'a>(owner: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    let value = owner.get(c"next")?.call(owner.get(c"iterator")?, args)?;
    if owner.get(c"sync")?.truthy()? {
        sync_result(value)
    } else {
        resolved(value)
    }
}
fn sync_result(value: L<'_>) -> Result<L<'_>> {
    if !object(value)? && !callable(value)? {
        return Err(value.type_error("Iterator result is not an object"));
    }
    let done = value.get(c"done")?.truthy()?;
    let item = value.get(c"value")?;
    then(
        item,
        fields(value, &[("done", flag(value, done)?)])?,
        |p, a| result(p, a[0], p.get(c"done")?.truthy()?),
    )
}
pub(super) fn close<'a>(owner: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    let iterator = owner.get(c"iterator")?;
    let method = iterator.get(c"return")?;
    if method.nullish()? {
        return resolved(result(
            owner,
            args.first().copied().unwrap_or(undef(owner)?),
            true,
        )?);
    }
    let value = method.call(iterator, args)?;
    if owner.get(c"sync")?.truthy()? {
        sync_result(value)
    } else {
        resolved(value)
    }
}
pub(super) fn checked(v: L<'_>) -> Result<L<'_>> {
    if !object(v)? && !callable(v)? {
        Err(v.type_error("Iterator result is not an object"))
    } else {
        Ok(v)
    }
}
pub(super) fn generator(p: L<'_>) -> Result<L<'_>> {
    let owner = state(
        p,
        &[
            ("source", p.get(c"source")?),
            ("capture", p.get(c"capture")?),
            ("replay", p.get(c"replay")?),
            ("queue", array(p)?),
            ("running", flag(p, false)?),
            ("done", flag(p, false)?),
        ],
    )?;
    let out = obj(p)?;
    for (name, kind) in [("next", 0), ("return", 1), ("throw", 2)] {
        let f = function(owner, name, 1, 1, move |p, a| {
            let request = state(
                p,
                &[
                    ("generator", p),
                    ("argument", a[0]),
                    ("kind", num(p, kind as f64)?),
                ],
            )?;
            promise(request, |r, a| {
                callbacks(r, a)?;
                let p = r.get(c"generator")?;
                push(p.get(c"queue")?, r)?;
                if !p.get(c"running")?.truthy()? {
                    pump(p)?;
                }
                undef(r)
            })
        })?;
        call(
            p.global()?.get(c"Object")?,
            c"defineProperty",
            &[
                out,
                text(p, name)?,
                fields(
                    p,
                    &[
                        ("value", f),
                        ("writable", flag(p, true)?),
                        ("configurable", flag(p, true)?),
                    ],
                )?,
            ],
        )?;
    }
    out.define_key(
        p.global()?.get(c"Symbol")?.get(c"asyncIterator")?,
        function(out, "[Symbol.asyncIterator]", 0, 0, constant)?,
    )?;
    Ok(out)
}
fn finish<'a>(r: L<'a>, value: L<'a>, failed: bool) -> Result<L<'a>> {
    let p = r.get(c"generator")?;
    r.get(if failed { c"reject" } else { c"resolve" })?
        .call_plain(&[value])?;
    call(p.get(c"queue")?, c"shift", &[])?;
    p.set(c"running", flag(p, false)?)?;
    pump(p)?;
    undef(p)
}
fn pump(p: L<'_>) -> Result<()> {
    if length(p.get(c"queue")?)? == 0 {
        return Ok(());
    }
    p.set(c"running", flag(p, true)?)?;
    let request = p.get(c"queue")?.element(0)?;
    let job = async_result(request, || operate(request))?;
    call(
        job,
        c"then",
        &[
            function(request, "", 1, 1, |r, a| finish(r, a[0], false))?,
            function(request, "", 1, 1, |r, a| {
                r.get(c"generator")?.set(c"done", flag(r, true)?)?;
                finish(r, a[0], true)
            })?,
        ],
    )?;
    Ok(())
}
fn operate(r: L<'_>) -> Result<L<'_>> {
    let p = r.get(c"generator")?;
    let kind = r.get(c"kind")?.number()?;
    let argument = r.get(c"argument")?;
    if p.get(c"done")?.truthy()? || (p.get(c"iterator")?.undefined()? && kind != 0.) {
        p.set(c"done", flag(p, true)?)?;
        if kind == 2. {
            return Err(argument.throw_error());
        }
        return then(if kind == 1. { argument } else { undef(p)? }, p, |p, a| {
            result(p, a[0], true)
        });
    }
    if p.get(c"iterator")?.undefined()? {
        p.set(c"iterator", open(p.get(c"source")?)?)?;
    }
    let iterator = p.get(c"iterator")?;
    if kind != 0. && !p.get(c"replay")?.truthy()? {
        let job = async_result(p, || close(iterator, &[]))?;
        if kind == 2. {
            // A thrown completion takes precedence over IteratorClose failure.
            let job = call(job, c"catch", &[function(p, "", 0, 0, no_op)?])?;
            return then(job, r, |r, _| Err(r.get(c"argument")?.throw_error()));
        }
        return then(job, r, |r, a| {
            checked(a[0])?;
            let p = r.get(c"generator")?;
            p.set(c"done", flag(p, true)?)?;
            then(r.get(c"argument")?, p, |p, a| result(p, a[0], true))
        });
    }
    let job = if kind == 0. {
        if p.get(c"replay")?.truthy()? {
            next(iterator, &[argument])?
        } else {
            next(iterator, &[])?
        }
    } else if kind == 1. {
        close(iterator, &[argument])?
    } else {
        let inner = iterator.get(c"iterator")?;
        let method = inner.get(c"throw")?;
        if method.nullish()? {
            return then(close(iterator, &[])?, r, |r, a| {
                checked(a[0])?;
                Err(r.type_error("The iterator does not provide a 'throw' method"))
            });
        }
        let value = method.call(inner, &[argument])?;
        if iterator.get(c"sync")?.truthy()? {
            sync_result(value)?
        } else {
            resolved(value)?
        }
    };
    then(job, r, |r, a| {
        let p = r.get(c"generator")?;
        let value = checked(a[0])?;
        let done = value.get(c"done")?.truthy()?;
        let chunk = value.get(c"value")?;
        if done {
            p.set(c"done", flag(p, true)?)?;
            let v = if r.get(c"kind")?.number()? == 1. {
                chunk
            } else {
                undef(p)?
            };
            return result(p, v, true);
        }
        if !p.get(c"replay")?.truthy()? {
            let captured = p.get(c"capture")?.call_plain(&[chunk]);
            if let Err(error) = captured {
                let cause = caught_value(p, error)?;
                let owner = fields(r, &[("cause", cause)])?;
                let closed = async_result(p, || close(p.get(c"iterator")?, &[]))?;
                let closed = call(closed, c"catch", &[function(p, "", 0, 0, no_op)?])?;
                return then(closed, owner, |p, _| Err(p.get(c"cause")?.throw_error()));
            }
        }
        let yielded = then(chunk, p, |p, a| result(p, a[0], false))?;
        if p.get(c"replay")?.truthy()? {
            return Ok(yielded);
        }
        recover(yielded, p, |p, a| {
            let owner = fields(p, &[("cause", a[0])])?;
            let closed = async_result(p, || close(p.get(c"iterator")?, &[]))?;
            then(
                call(closed, c"catch", &[function(p, "", 0, 0, no_op)?])?,
                owner,
                |p, _| Err(p.get(c"cause")?.throw_error()),
            )
        })
    })
}
