use super::*;

pub(super) fn send<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = session(p, a[0])?;
    let promise = p.global()?.get(c"Promise")?;
    if !s.truthy()? {
        return call(
            promise,
            c"reject",
            &[error_value(
                p,
                &format!("stream session \"{}\" not ensured", fold_string(a[0])?),
            )?],
        );
    }
    let args = fields(
        s,
        &[
            ("state", s),
            ("text", a[1]),
            ("onEvent", a[2]),
            ("options", a[3]),
        ],
    )?;
    promise.construct(&[function(args, "enqueue", 2, 2, |ctx, a| {
        let s = ctx.get(c"state")?;
        let q = fields(
            s,
            &[
                ("text", ctx.get(c"text")?),
                ("onEvent", ctx.get(c"onEvent")?),
                ("resolve", a[0]),
                ("reject", a[1]),
                (
                    "onTiming",
                    fallback(
                        default_object(ctx.get(c"options")?)?.get(c"onTiming")?,
                        V::Null,
                    )?,
                ),
                ("eventCount", num(s, 0.)?),
                ("resumeRecoveryAttempt", num(s, 0.)?),
            ],
        )?;
        call(s.get(c"queue")?, c"push", &[q])?;
        pump(s)?;
        undef(s)
    })?])
}
pub(super) fn pump(s: L<'_>) -> Result<()> {
    if !current(s)? || prop(s, c"busy")? || prop(s, c"recycling")? {
        return Ok(());
    }
    let p = s.get(c"ports")?;
    let closer = p.get(c"closer")?;
    let name = s.get(c"name")?;
    if call(closer, c"isClosing", &[name])?.truthy()? {
        if !prop(s, c"joiningClose")? {
            set_bool(s, c"joiningClose", true)?;
            then(call(closer, c"drained", &[name])?, s, |s, _| {
                set_bool(s, c"joiningClose", false)?;
                pump(s)?;
                undef(s)
            })?;
        }
        return Ok(());
    }
    let queue = s.get(c"queue")?;
    let item = call(queue, c"shift", &[])?;
    if !item.truthy()? {
        return Ok(());
    }
    if alive(s)? {
        let env = s.get(c"env")?;
        let vault = s.get(c"spawnedVault")?;
        if !vault.nullish()? && !port(s, c"envDigest", &[env])?.equals(vault)? {
            set_bool(s, c"recycleRequested", true)?;
        }
        let fp = s.get(c"spawnedFingerprint")?;
        let route_changed = !fp.nullish()? && !process::fingerprint(s, env)?.equals(fp)?;
        let requested = prop(s, c"recycleRequested")?;
        if route_changed || requested {
            if !bg(s)? {
                call(queue, c"unshift", &[item])?;
                set_bool(s, c"recycleRequested", false)?;
                process::recycle(s)?;
                return Ok(());
            }
            if route_changed {
                let err = error_value(s, "Background work still owns the process")?;
                err.set(c"code", text(s, "CHAT_BACKGROUND_ACTIVE")?)?;
                call(item, c"reject", &[err])?;
                return Ok(());
            }
        }
    } else if let Err(e) = process::spawn(s) {
        let err = match s.exception_value()? {
            Some(v) => v,
            None => error_value(s, &e.reason)?,
        };
        call(item, c"reject", &[err])?;
        return Ok(());
    }
    let control = s.get(c"monitorControl")?;
    if control.truthy()? && !prop(control, c"ready")? {
        call(queue, c"unshift", &[item])?;
        return Ok(());
    }
    set_bool(s, c"busy", true)?;
    s.set(c"current", item)?;
    clear_idle(s)?;
    quiet(item, c"onTiming", &[text(s, "spawned")?])?;
    let written = (|| {
        let block = fields(
            s,
            &[("type", text(s, "text")?), ("text", item.get(c"text")?)],
        )?;
        let message = fields(
            s,
            &[("role", text(s, "user")?), ("content", list(s, &[block])?)],
        )?;
        let envelope = fields(s, &[("type", text(s, "user")?), ("message", message)])?;
        let line = call(
            json_call(s, c"stringify", envelope)?,
            c"concat",
            &[text(s, "\n")?],
        )?;
        call(s.get(c"proc")?.get(c"stdin")?, c"write", &[line])
    })();
    match written {
        Ok(_) => quiet(item, c"onTiming", &[text(s, "sent")?])?,
        Err(e) => {
            let err = match s.exception_value()? {
                Some(v) => v,
                None => error_value(s, &e.reason)?,
            };
            set_bool(s, c"busy", false)?;
            s.set(c"current", null(s)?)?;
            call(item, c"reject", &[err])?;
        }
    }
    Ok(())
}
