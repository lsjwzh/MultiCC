use super::*;
pub(super) fn response<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let sink = require(p, "node:stream")?
        .get(c"Writable")?
        .construct(&[a[1]])?;
    let owner = state(p, &[("res", a[0]), ("writeHead", a[2])])?;
    call(
        p.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            sink,
            text(p, "headersSent")?,
            fields(
                p,
                &[(
                    "get",
                    function(owner, "get", 0, 0, |p, _| {
                        p.get(c"res")?.get(c"headersSent")
                    })?,
                )],
            )?,
        ],
    )?;
    sink.assign(
        c"writeHead",
        variadic(owner, "", 0, |p, a| {
            p.get(c"writeHead")?.call_plain(&[array_of(p, a)?])
        })?,
    )?;
    Ok(sink)
}
pub(super) fn request<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = state(p, &[("req", a[0]), ("replay", a[1]), ("capture", a[2])])?;
    let get = function(owner, "get", 2, 2, |p, a| {
        if a[1].equals(p.global()?.get(c"Symbol")?.get(c"asyncIterator")?)? {
            let owner = state(
                p,
                &[
                    ("target", a[0]),
                    ("replay", p.get(c"replay")?),
                    ("capture", p.get(c"capture")?),
                ],
            )?;
            return function(owner, "", 0, 0, |p, _| {
                let replay = p.get(c"replay")?;
                let owner = state(
                    p,
                    &[
                        (
                            "source",
                            if replay.truthy()? {
                                replay
                            } else {
                                p.get(c"target")?
                            },
                        ),
                        ("replay", flag(p, replay.truthy()?)?),
                        ("capture", p.get(c"capture")?),
                    ],
                )?;
                super::super::iteration::generator(owner)
            });
        }
        proxy_member(p, a[0], a[1])
    })?;
    p.global()?
        .get(c"Proxy")?
        .construct(&[a[0], fields(p, &[("get", get)])?])
}
pub(super) fn observe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let res = a[0];
    let write = res.get(c"write")?;
    if callable(write)? {
        let owner = state(p, &[("callback", a[1]), ("write", flag(p, true)?)])?;
        res.assign(c"write", wrap_method(owner, write)?)?;
    }
    let end = res.get(c"end")?;
    if callable(end)? {
        let owner = state(p, &[("callback", a[2]), ("write", flag(p, false)?)])?;
        res.assign(c"end", wrap_method(owner, end)?)?;
    }
    if callable(res.get(c"once")?)? {
        call(res, c"once", &[text(p, "finish")?, a[2]])?;
        call(res, c"once", &[text(p, "close")?, a[3]])?;
        call(res, c"once", &[text(p, "error")?, a[3]])?;
    }
    undef(p)
}
fn wrap_method<'a>(p: L<'a>, method: L<'a>) -> Result<L<'a>> {
    let apply = function(p, "apply", 3, 3, |p, a| {
        if p.get(c"write")?.truthy()? {
            p.get(c"callback")?.call_plain(&[a[2].element(0)?])?;
        } else {
            p.get(c"callback")?.call_plain(&[])?;
        }
        call(p.global()?.get(c"Reflect")?, c"apply", &[a[0], a[1], a[2]])
    })?;
    p.global()?
        .get(c"Proxy")?
        .construct(&[method, fields(p, &[("apply", apply)])?])
}
pub(super) fn stopper<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let owner = state(p, &[("schedule", a[0])])?;
    function(owner, "", 2, 2, |p, a| {
        let owner = state(p, &[("proc", a[0])])?;
        owner.catch(|| call(a[0], c"kill", &[text(p, "SIGTERM")?]))?;
        let callback = function(owner, "", 0, 0, |p, _| {
            let proc = p.get(c"proc")?;
            if proc.get(c"exitCode")?.nullish()? && proc.get(c"signalCode")?.nullish()? {
                p.catch(|| call(proc, c"kill", &[text(p, "SIGKILL")?]))?;
            }
            undef(p)
        })?;
        let timer = p.get(c"schedule")?.call_plain(&[callback, a[1]])?;
        owner.set(c"timer", timer)?;
        unref(timer)?;
        optional_call(
            a[0],
            c"once",
            &[
                text(p, "exit")?,
                function(owner, "", 0, 0, |p, _| {
                    clear_timer(p, c"timer")?;
                    undef(p)
                })?,
            ],
        )?;
        undef(p)
    })
}
