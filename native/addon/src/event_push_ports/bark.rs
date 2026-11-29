//! Bark device state, virtual legacy configuration and delivery accounting.
use super::{errors, util::*};
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let api = methods(
        p,
        &[
            ("createBarkDevices", 1, create),
            ("normalizeBarkUrl", 1, |p, a| normalize(p, a[0])),
            ("deliverBark", 4, super::bark_transport::deliver),
        ],
    )?;
    api.set(
        c"BarkDeviceError",
        root(p)?.get(c"errors")?.get(c"BarkDeviceError")?,
    )?;
    Ok(api)
}
pub(super) fn normalize<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if value.kind()? != sys::ValueType::napi_string
        || length(value)? > 2048
        || matches(call(value, c"trim", &[])?, r"[\s•]")?
    {
        return Err(errors::bark(p, "invalid_bark_address", 400.)?);
    }
    let Some(url) = p.catch(|| {
        p.global()?
            .get(c"URL")?
            .construct(&[call(value, c"trim", &[])?])
    })?
    else {
        return Err(errors::bark(p, "invalid_bark_address", 400.)?);
    };
    if (!eq(url.get(c"protocol")?, "https:")? && !eq(url.get(c"protocol")?, "http:")?)
        || url.get(c"username")?.truthy()?
        || url.get(c"password")?.truthy()?
    {
        return Err(errors::bark(p, "invalid_bark_address", 400.)?);
    }
    let pieces = call(url.get(c"pathname")?, c"split", &[text(p, "/")?])?;
    let segments = array(p)?;
    for i in 0..length(pieces)? {
        let v = pieces.element(i)?;
        if v.truthy()? {
            push(segments, v)?;
        }
    }
    if length(segments)? == 0
        || call(
            regex(p, r"^(YOUR_KEY|yourkey)$", "i")?,
            c"test",
            &[segments.element(0)?],
        )?
        .truthy()?
    {
        return Err(errors::bark(p, "invalid_bark_address", 400.)?);
    }
    let suffix = if eq(url.get(c"hostname")?, "api.day.app")? {
        segments.element(0)?
    } else {
        join(segments, "/")?
    };
    url.assign(c"pathname", cat(p, &[text(p, "/")?, suffix])?)?;
    url.assign(c"search", text(p, "")?)?;
    url.assign(c"hash", text(p, "")?)?;
    replace(call(url, c"toString", &[])?, r"/$", "", "")
}
fn device_name<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if value.kind()? != sys::ValueType::napi_string
        || !call(value, c"trim", &[])?.truthy()?
        || length(call(value, c"trim", &[])?)? > 60
    {
        return Err(errors::bark(p, "invalid_device_name", 400.)?);
    }
    call(value, c"trim", &[])
}
pub(super) fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = a[0];
    let file = d.get(c"file")?;
    let legacy = with_default(
        d.get(c"getLegacyUrl")?,
        function(p, "getLegacyUrl", 0, 0, |p, _| text(p, ""))?,
    )?;
    let write = with_default(d.get(c"write")?, root(p)?.get(c"writeJson")?)?;
    let deliver = with_default(
        d.get(c"deliver")?,
        function(p, "deliverBark", 4, 4, super::bark_transport::deliver)?,
    )?;
    let state = fields(
        p,
        &[
            ("ports", root(p)?),
            ("file", file),
            ("getLegacyUrl", legacy),
            ("write", write),
            ("deliver", deliver),
            ("state", undef(p)?),
            ("health", map(p)?),
        ],
    )?;
    methods(
        state,
        &[
            ("list", 0, view),
            ("add", 1, add),
            ("update", 2, update),
            ("remove", 1, remove),
            ("send", 4, send),
            ("hasEnabled", 0, enabled),
        ],
    )
}
fn read(p: L<'_>) -> Result<L<'_>> {
    let state = p.get(c"state")?;
    if state.truthy()? {
        return Ok(state);
    }
    let loaded = (|| {
        let parsed = read_json(p, p.get(c"file")?)?;
        let devices = parsed.get(c"devices")?;
        let legacy = parsed.get(c"legacy")?;
        let mut invalid = !parsed.get(c"version")?.is_number(1.)? || !devices.is_array()?;
        if !invalid {
            invalid = length(devices)? > 20 || !legacy.truthy()? || !object(legacy)?;
        }
        let ids = set(p)?;
        if !invalid {
            for i in 0..length(devices)? {
                let d = devices.element(i)?;
                if d.get(c"id")?.kind()? != sys::ValueType::napi_string
                    || eq(d.get(c"id")?, "legacy")?
                    || d.get(c"enabled")?.kind()? != sys::ValueType::napi_boolean
                    || !normalize(p, d.get(c"url")?)?.equals(d.get(c"url")?)?
                    || !device_name(p, d.get(c"name")?)?.equals(d.get(c"name")?)?
                {
                    invalid = true;
                    break;
                }
            }
        }
        if !invalid {
            for i in 0..length(devices)? {
                call(ids, c"add", &[devices.element(i)?.get(c"id")?])?;
            }
            invalid = size(ids)? != length(devices)? as f64;
        }
        if invalid {
            return Err(error_value(p, "schema")?.throw_error());
        }
        Ok(parsed)
    })();
    let state = match loaded {
        Ok(state) => state,
        Err(error) => {
            let e = caught_value(p, error)?;
            if !eq(e.get(c"code")?, "ENOENT")? {
                return Err(errors::bark(p, "bark_storage_unavailable", 503.)?);
            }
            fields(
                p,
                &[
                    ("version", num(p, 1.)?),
                    ("devices", array(p)?),
                    ("legacy", obj(p)?),
                ],
            )?
        }
    };
    p.set(c"state", state)?;
    Ok(state)
}
fn commit<'a>(p: L<'a>, next: L<'a>) -> Result<()> {
    if p.catch(|| p.get(c"write")?.call_plain(&[p.get(c"file")?, next]))?
        .is_none()
    {
        return Err(errors::bark(p, "bark_storage_unavailable", 503.)?);
    }
    p.set(c"state", next)
}
fn rows(p: L<'_>) -> Result<L<'_>> {
    let current = read(p)?;
    let url = p.get(c"getLegacyUrl")?.call_plain(&[])?;
    let out = array(p)?;
    let legacy = current.get(c"legacy")?;
    if url.truthy()? && !legacy.get(c"removed")?.truthy()? {
        push(
            out,
            fields(
                p,
                &[
                    ("id", text(p, "legacy")?),
                    ("name", or(legacy.get(c"name")?, text(p, "原有手机")?)?),
                    ("url", url),
                    ("enabled", flag(p, !legacy.get(c"enabled")?.is_false()?)?),
                    ("legacy", flag(p, true)?),
                ],
            )?,
        )?;
    }
    let devices = current.get(c"devices")?;
    for i in 0..length(devices)? {
        push(out, devices.element(i)?)?;
    }
    Ok(out)
}
fn view<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let devices = rows(p)?;
    let out = array(p)?;
    for i in 0..length(devices)? {
        let d = devices.element(i)?;
        let id = d.get(c"id")?;
        let name = d.get(c"name")?;
        let enabled = d.get(c"enabled")?;
        let legacy = d.get(c"legacy")?;
        let url = d.get(c"url")?;
        let origin = p
            .catch(|| p.global()?.get(c"URL")?.construct(&[url])?.get(c"origin"))?
            .unwrap_or(text(p, "")?);
        push(
            out,
            merged(
                p,
                &[
                    fields(
                        p,
                        &[
                            ("id", id),
                            ("name", name),
                            ("enabled", enabled),
                            ("legacy", flag(p, legacy.truthy()?)?),
                            ("origin", origin),
                        ],
                    )?,
                    get(p.get(c"health")?, id)?,
                ],
            )?,
        )?;
    }
    Ok(out)
}
fn exists<'a>(p: L<'a>, id: L<'a>) -> Result<bool> {
    let devices = rows(p)?;
    for i in 0..length(devices)? {
        if devices.element(i)?.get(c"id")?.equals(id)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn add<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let url = normalize(p, a[0].get(c"url")?)?;
    let name = device_name(p, a[0].get(c"name")?)?;
    let devices = rows(p)?;
    for i in 0..length(devices)? {
        if p.catch(|| normalize(p, devices.element(i)?.get(c"url")?)?.equals(url))?
            .unwrap_or(false)
        {
            return Err(errors::bark(p, "device_already_added", 409.)?);
        }
    }
    if length(rows(p)?)? >= 20 {
        return Err(errors::bark(p, "device_limit_reached", 400.)?);
    }
    let device = fields(
        p,
        &[
            ("id", call(root(p)?.get(c"crypto")?, c"randomUUID", &[])?),
            ("name", name),
            ("url", url),
            ("enabled", flag(p, true)?),
        ],
    )?;
    let current = read(p)?;
    let devices = slice(read(p)?.get(c"devices")?, 0., None)?;
    push(devices, device)?;
    commit(p, copy(current, &[("devices", devices)])?)?;
    device.get(c"id")
}
fn update<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    let patch = a[1];
    if !exists(p, id)? {
        return Err(errors::bark(p, "device_not_found", 404.)?);
    }
    let changes = obj(p)?;
    if own(patch, text(p, "name")?)? {
        changes.set(c"name", device_name(p, patch.get(c"name")?)?)?;
    }
    if own(patch, text(p, "enabled")?)? {
        if patch.get(c"enabled")?.kind()? != sys::ValueType::napi_boolean {
            return Err(errors::bark(p, "invalid_enabled", 400.)?);
        }
        changes.set(c"enabled", patch.get(c"enabled")?)?;
    }
    let current = read(p)?;
    let next = if eq(id, "legacy")? {
        copy(
            current,
            &[("legacy", merged(p, &[current.get(c"legacy")?, changes])?)],
        )?
    } else {
        let devices = current.get(c"devices")?;
        let next = array(p)?;
        for i in 0..length(devices)? {
            let d = devices.element(i)?;
            push(
                next,
                if d.get(c"id")?.equals(id)? {
                    merged(p, &[d, changes])?
                } else {
                    d
                },
            )?;
        }
        copy(current, &[("devices", next)])?
    };
    commit(p, next)?;
    undef(p)
}
fn remove<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = a[0];
    if !exists(p, id)? {
        return Err(errors::bark(p, "device_not_found", 404.)?);
    }
    let current = read(p)?;
    let next = if eq(id, "legacy")? {
        copy(
            current,
            &[(
                "legacy",
                copy(current.get(c"legacy")?, &[("removed", flag(p, true)?)])?,
            )],
        )?
    } else {
        let devices = current.get(c"devices")?;
        let next = array(p)?;
        for i in 0..length(devices)? {
            let d = devices.element(i)?;
            if !d.get(c"id")?.equals(id)? {
                push(next, d)?;
            }
        }
        copy(current, &[("devices", next)])?
    };
    commit(p, next)?;
    delete(p.get(c"health")?, id)?;
    undef(p)
}
fn enabled<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let devices = rows(p)?;
    for i in 0..length(devices)? {
        if devices.element(i)?.get(c"enabled")?.truthy()? {
            return flag(p, true);
        }
    }
    flag(p, false)
}
fn send<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(p, || {
        let devices = rows(p)?;
        let targets = array(p)?;
        for i in 0..length(devices)? {
            let d = devices.element(i)?;
            if if a[3].truthy()? {
                d.get(c"id")?.equals(a[3])?
            } else {
                d.get(c"enabled")?.truthy()?
            } {
                push(targets, d)?;
            }
        }
        if a[3].truthy()? && length(targets)? == 0 {
            return Err(errors::bark(p, "device_not_found", 404.)?);
        }
        let seen = set(p)?;
        let unique = array(p)?;
        for i in 0..length(targets)? {
            let d = targets.element(i)?;
            let key = p
                .catch(|| normalize(p, d.get(c"url")?))?
                .unwrap_or(d.get(c"url")?);
            if !has(seen, key)? {
                call(seen, c"add", &[key])?;
                push(unique, d)?;
            }
        }
        let pending = array(p)?;
        for i in 0..length(unique)? {
            let d = unique.element(i)?;
            let f = fields(p, &[("owner", p), ("device", d)])?;
            let sent = async_result(f, || {
                p.get(c"deliver")?
                    .call_plain(&[normalize(p, d.get(c"url")?)?, a[0], a[1], a[2]])
            })?;
            let sent = recover(sent, f, |p, _| {
                fields(
                    p,
                    &[
                        ("ok", flag(p, false)?),
                        ("error", text(p, "delivery_error")?),
                    ],
                )
            })?;
            push(
                pending,
                then(sent, f, |f, a| {
                    let p = f.get(c"owner")?;
                    let d = f.get(c"device")?;
                    let result = a[0];
                    put(
                        p.get(c"health")?,
                        d.get(c"id")?,
                        fields(
                            p,
                            &[
                                ("lastSendTime", date_now(p)?),
                                ("lastSuccess", result.get(c"ok")?),
                                ("lastError", or(result.get(c"error")?, text(p, "")?)?),
                            ],
                        )?,
                    )?;
                    merged(p, &[fields(p, &[("id", d.get(c"id")?)])?, result])
                })?,
            )?;
        }
        then(all(pending)?, p, |p, a| {
            let results = a[0];
            let mut every = length(results)? > 0;
            let mut accepted = 0.;
            for i in 0..length(results)? {
                if !results.element(i)?.get(c"ok")?.truthy()? {
                    every = false;
                    break;
                }
            }
            for i in 0..length(results)? {
                if results.element(i)?.get(c"ok")?.truthy()? {
                    accepted += 1.;
                }
            }
            fields(
                p,
                &[
                    ("ok", flag(p, every)?),
                    ("accepted", num(p, accepted)?),
                    ("results", results),
                ],
            )
        })
    })
}
