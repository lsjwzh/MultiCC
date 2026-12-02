use super::*;
pub(super) fn name(backend: L<'_>) -> Result<&'static str> {
    Ok(if backend.is_string("zcode-app-server")? {
        "zcode"
    } else if backend.is_string("agy-stream-json")? {
        "agy"
    } else {
        "codex"
    })
}
pub(super) fn extra<'a>(s: L<'a>, key: &CStr) -> Result<L<'a>> {
    if s.get(c"protocol")?.is_string("agy")? {
        s.get(c"ports")?.get(c"agy")?.get(key)
    } else {
        undef(s)
    }
}
pub(super) fn fingerprint(s: L<'_>) -> Result<L<'_>> {
    if s.get(c"protocol")?.is_string("agy")? {
        return call(
            s.get(c"ports")?.get(c"agy")?,
            c"fingerprint",
            &[s.get(c"env")?],
        );
    }
    text(
        s,
        &multicc_core::resident_app::fingerprint(
            &crate::chat_file_work::data(s.get(c"env")?)?,
            s.get(c"protocol")?.is_string("zcode")?,
        ),
    )
}
pub(super) fn args(s: L<'_>) -> Result<L<'_>> {
    let base = s.get(c"baseArgs")?;
    let id = s.get(c"threadId")?;
    if s.get(c"protocol")?.is_string("agy")? {
        return call(s.get(c"ports")?.get(c"agy")?, c"resumeArgs", &[base, id]);
    }
    let out = array(s)?;
    if s.get(c"protocol")?.is_string("zcode")? {
        let mut skip = false;
        base.for_each(|v| {
            if skip {
                skip = false;
                return Ok(());
            }
            if v.is_string("--session")? {
                skip = true;
            } else {
                call(out, c"push", &[v])?;
            }
            Ok(())
        })?;
        if id.truthy()? {
            if out.get(c"length")?.number()? > 0.0 && out.element(0)?.is_string("zcode-bridge")? {
                call(
                    out,
                    c"splice",
                    &[num(s, 1.0)?, num(s, 0.0)?, text(s, "--session")?, id],
                )?;
            } else {
                call(out, c"unshift", &[text(s, "--session")?, id])?;
            }
        }
    } else {
        base.for_each(|v| {
            call(out, c"push", &[v])?;
            Ok(())
        })?;
        if id.truthy()? {
            call(out, c"push", &[text(s, "--thread-id")?, id])?;
        }
    }
    Ok(out)
}
fn count(v: L<'_>) -> Result<L<'_>> {
    let number = v.explicit_number()?;
    num(v, if number.is_nan() { 0. } else { number.max(0.) })
}
pub(super) fn read<'a>(s: L<'a>, event: L<'a>) -> Result<L<'a>> {
    if s.get(c"protocol")?.is_string("agy")? {
        return call(s.get(c"ports")?.get(c"agy")?, c"read", &[event]);
    }
    if s.get(c"protocol")?.is_string("zcode")? {
        if !event.truthy()? || event.get(c"type")?.kind()? != sys::ValueType::napi_string {
            return null(s);
        }
        let ty = event.get(c"type")?;
        if ty.is_string("multicc_turn_end")? {
            return fields(s, &[("forward", flag(s, false)?), ("done", flag(s, true)?)]);
        }
        if ty.is_string("multicc_background")? {
            return fields(
                s,
                &[
                    ("forward", flag(s, false)?),
                    ("background", count(event.get(c"active")?)?),
                ],
            );
        }
        let id = event.get(c"sessionID")?;
        let id =
            if id.kind()? == sys::ValueType::napi_string && fold_string(id)?.starts_with("sess_") {
                id
            } else {
                null(s)?
            };
        return fields(
            s,
            &[
                ("forward", flag(s, true)?),
                ("nativeId", id),
                ("done", flag(s, false)?),
            ],
        );
    }
    if !event.truthy()? || !event.get(c"method")?.truthy()? {
        return null(s);
    }
    let method = event.get(c"method")?;
    if method.is_string("multicc/background")? {
        let e = event.get(c"params")?.optional(c"event")?;
        return fields(
            s,
            &[
                ("forward", flag(s, false)?),
                ("taskEvent", e),
                ("background", count(e.optional(c"active")?)?),
            ],
        );
    }
    let native_id = if method.is_string("thread/started")? {
        let t = event.get(c"params")?.optional(c"thread")?;
        let id = t.optional(c"id")?;
        if id.truthy()? {
            id
        } else {
            fallback(t.optional(c"sessionId")?, V::Null)?
        }
    } else {
        null(s)?
    };
    fields(
        s,
        &[
            ("forward", flag(s, true)?),
            ("nativeId", native_id),
            ("done", flag(s, method.is_string("turn/completed")?)?),
        ],
    )
}
