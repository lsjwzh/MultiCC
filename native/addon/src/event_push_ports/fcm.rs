//! FCM device registration and bounded delivery with replacement-safe cleanup.
use super::util::*;
const MAX_AGE: f64 = 45. * 86400000.;
fn valid_id(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string && matches(v, r"^[a-zA-Z0-9_-]{16,128}$")?)
}
fn valid_token(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string && matches(v, r"^[a-zA-Z0-9_:\-]{20,4096}$")?)
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    defaulted_methods(p, &[("createFcmDevices", 0, 1, create)])
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let file = d.get(c"file")?;
    let mut transport = d.get(c"transport")?;
    if transport.undefined()? {
        transport = root(p)?.get(c"createFcmTransport")?.call_plain(&[])?;
    }
    let write = with_default(d.get(c"write")?, root(p)?.get(c"writeJson")?)?;
    let clock = with_default(d.get(c"now")?, p.global()?.get(c"Date")?.get(c"now")?)?;
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("file", file),
            ("transport", transport),
            ("write", write),
            ("now", clock),
            ("devices", array(p)?),
            ("storageError", flag(p, false)?),
        ],
    )?;
    let loaded = (|| {
        let data = read_json(state, file)?;
        if !data.get(c"version")?.is_number(1.)? || !data.get(c"devices")?.is_array()? {
            return Err(error_value(p, "invalid")?.throw_error());
        }
        let devices = data.get(c"devices")?;
        let filtered = array(p)?;
        for i in 0..length(devices)? {
            let d = devices.element(i)?;
            if valid_id(d.get(c"id")?)?
                && valid_id(d.get(c"binding")?)?
                && valid_token(d.get(c"token")?)?
                && finite(d.get(c"updatedAt")?)?
            {
                push(filtered, d)?;
            }
        }
        state.set(c"devices", filtered)
    })();
    if let Err(error) = loaded {
        let e = caught_value(p, error)?;
        state.set(c"storageError", flag(p, !eq(e.get(c"code")?, "ENOENT")?)?)?;
    }
    defaulted_methods(
        state,
        &[
            ("status", 0, 0, status),
            ("register", 1, 1, register),
            ("remove", 0, 1, remove),
            ("send", 2, 2, send),
            ("hasEnabled", 0, 0, enabled),
        ],
    )
}
fn save<'a>(p: L<'a>, next: L<'a>) -> Result<()> {
    if p.get(c"storageError")?.truthy()? {
        return Err(error_value(p, "FCM_STORAGE_UNAVAILABLE")?.throw_error());
    }
    p.get(c"write")?.call_plain(&[
        p.get(c"file")?,
        fields(p, &[("version", num(p, 1.)?), ("devices", next)])?,
        fields(p, &[("mode", num(p, 384.)?)])?,
    ])?;
    p.set(c"devices", next)
}
fn active(p: L<'_>) -> Result<L<'_>> {
    let devices = p.get(c"devices")?;
    let out = array(p)?;
    for i in 0..length(devices)? {
        let d = devices.element(i)?;
        if now(p)?.number()? - d.get(c"updatedAt")?.number()? < MAX_AGE {
            push(out, d)?;
        }
    }
    Ok(out)
}
fn status<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "configured",
                flag(p, p.get(c"transport")?.get(c"projectId")?.truthy()?)?,
            ),
            ("devices", num(p, length(active(p)?)? as f64)?),
            (
                "storageAvailable",
                flag(p, !p.get(c"storageError")?.truthy()?)?,
            ),
        ],
    )
}
fn answer<'a>(p: L<'a>, status: f64, error: Option<&str>) -> Result<L<'a>> {
    let out = fields(p, &[("status", num(p, status)?)])?;
    if let Some(e) = error {
        out.set(c"error", text(p, e)?)?;
    } else {
        out.set(c"ok", flag(p, true)?)?;
    }
    Ok(out)
}
fn register<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = or(a[0], obj(p)?)?;
    let id = input.get(c"id")?;
    let binding = input.get(c"binding")?;
    let token = input.get(c"token")?;
    let project = input.get(c"projectId")?;
    if !valid_id(id)? || !valid_id(binding)? || !valid_token(token)? {
        return answer(p, 400., Some("INVALID_FCM_DEVICE"));
    }
    let transport = p.get(c"transport")?;
    if !transport.get(c"projectId")?.truthy()? {
        return answer(p, 503., Some("FCM_NOT_CONFIGURED"));
    }
    if !project.equals(transport.get(c"projectId")?)? {
        return answer(p, 409., Some("FCM_PROJECT_MISMATCH"));
    }
    let current = active(p)?;
    let next = array(p)?;
    for i in 0..length(current)? {
        let d = current.element(i)?;
        if !d.get(c"id")?.equals(id)? && !d.get(c"token")?.equals(token)? {
            push(next, d)?;
        }
    }
    if length(next)? >= 100 {
        return answer(p, 409., Some("FCM_DEVICE_LIMIT"));
    }
    push(
        next,
        fields(
            p,
            &[
                ("id", id),
                ("binding", binding),
                ("token", token),
                (
                    "locale",
                    text(
                        p,
                        if eq(input.get(c"locale")?, "en")? {
                            "en"
                        } else {
                            "zh"
                        },
                    )?,
                ),
                ("updatedAt", now(p)?),
            ],
        )?,
    )?;
    save(p, next)?;
    answer(p, 200., None)
}
fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let id = d.get(c"id")?;
    let binding = d.get(c"binding")?;
    if !valid_id(id)? || !valid_id(binding)? {
        return answer(p, 400., Some("INVALID_FCM_DEVICE"));
    }
    let devices = p.get(c"devices")?;
    let next = array(p)?;
    for i in 0..length(devices)? {
        let d = devices.element(i)?;
        if !d.get(c"id")?.equals(id)? || !d.get(c"binding")?.equals(binding)? {
            push(next, d)?;
        }
    }
    save(p, next)?;
    answer(p, 200., None)
}
fn enabled<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    flag(
        p,
        p.get(c"transport")?.get(c"projectId")?.truthy()?
            && !p.get(c"storageError")?.truthy()?
            && length(active(p)?)? > 0,
    )
}
fn send<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        if !p.get(c"transport")?.get(c"projectId")?.truthy()? || p.get(c"storageError")?.truthy()? {
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("accepted", num(p, 0.)?),
                    ("failed", num(p, 0.)?),
                    ("code", text(p, "unavailable")?),
                ],
            );
        }
        let current = active(p)?;
        let targets = array(p)?;
        for i in 0..length(current)? {
            let d = current.element(i)?;
            if !a[1].truthy()? || d.get(c"id")?.equals(a[1])? {
                push(targets, d)?;
            }
        }
        let f = fields(
            p,
            &[
                ("owner", p),
                ("payload", a[0]),
                ("targets", targets),
                ("accepted", num(p, 0.)?),
                ("stale", array(p)?),
                ("eventId", uuid(p)?),
                ("offset", num(p, 0.)?),
            ],
        )?;
        chunk(f, &mut [])
    })
}
fn chunk<'a>(f: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let targets = f.get(c"targets")?;
    let offset = f.get(c"offset")?.number()? as u32;
    if offset >= length(targets)? {
        return complete(f);
    }
    let promises = array(f)?;
    for i in offset..(offset + 5).min(length(targets)?) {
        let d = targets.element(i)?;
        let each = fields(f, &[("frame", f), ("device", d)])?;
        let sent = async_result(each, || {
            let payload = f.get(c"payload")?;
            let payload = if callable(payload)? {
                payload.call_plain(&[d])?
            } else {
                payload
            };
            let data = fields(
                f,
                &[
                    ("binding", d.get(c"binding")?),
                    ("eventId", f.get(c"eventId")?),
                    (
                        "sessionId",
                        slice(
                            string(or(payload.get(c"sessionId")?, text(f, "")?)?)?,
                            0.,
                            Some(160.),
                        )?,
                    ),
                    (
                        "title",
                        slice(
                            string(or(payload.get(c"title")?, text(f, "MultiCC")?)?)?,
                            0.,
                            Some(120.),
                        )?,
                    ),
                    (
                        "body",
                        slice(
                            string(or(payload.get(c"body")?, text(f, "")?)?)?,
                            0.,
                            Some(600.),
                        )?,
                    ),
                ],
            )?;
            call(
                f.get(c"owner")?.get(c"transport")?,
                c"send",
                &[d.get(c"token")?, data],
            )
        })?;
        let sent = then(sent, each, |p, a| {
            let f = p.get(c"frame")?;
            if a[0].get(c"ok")?.truthy()? {
                f.set(c"accepted", num(f, f.get(c"accepted")?.number()? + 1.)?)?;
            }
            if eq(a[0].get(c"code")?, "unregistered")? {
                push(f.get(c"stale")?, p.get(c"device")?)?;
            }
            undef(p)
        })?;
        push(promises, recover(sent, each, |p, _| undef(p))?)?;
    }
    f.set(c"offset", num(f, (offset + 5) as f64)?)?;
    then(all(promises)?, f, chunk)
}
fn complete(f: L<'_>) -> Result<L<'_>> {
    let p = f.get(c"owner")?;
    let stale = f.get(c"stale")?;
    if length(stale)? > 0 {
        p.catch(|| {
            let devices = p.get(c"devices")?;
            let next = array(p)?;
            for i in 0..length(devices)? {
                let d = devices.element(i)?;
                let mut obsolete = false;
                for j in 0..length(stale)? {
                    let old = stale.element(j)?;
                    if old.get(c"id")?.equals(d.get(c"id")?)?
                        && old.get(c"token")?.equals(d.get(c"token")?)?
                        && old.get(c"binding")?.equals(d.get(c"binding")?)?
                    {
                        obsolete = true;
                        break;
                    }
                }
                if !obsolete {
                    push(next, d)?;
                }
            }
            save(p, next)
        })?;
    }
    let count = length(f.get(c"targets")?)? as f64;
    let accepted = f.get(c"accepted")?.number()?;
    fields(
        f,
        &[
            ("ok", flag(f, count > 0. && accepted == count)?),
            ("accepted", num(f, accepted)?),
            ("failed", num(f, count - accepted)?),
        ],
    )
}
