use super::*;
fn etag(response: L<'_>) -> Result<L<'_>> {
    Ok(response
        .catch(|| {
            let headers = if response.truthy()? {
                response.get(c"headers")?
            } else {
                response
            };
            let v = if headers.truthy()? && callable(headers.get(c"get")?)? {
                call(headers, c"get", &[text(response, "etag")?])?
            } else {
                null(response)?
            };
            if v.kind()? == sys::ValueType::napi_string && v.truthy()? {
                Ok(v)
            } else {
                null(response)
            }
        })?
        .unwrap_or(null(response)?))
}
fn persisted_meta<'a>(s: L<'a>, tag: L<'a>, at: L<'a>) -> Result<L<'a>> {
    json_call(
        s,
        c"stringify",
        fields(
            s,
            &[
                ("etag", tag),
                ("fetchedAt", at),
                ("url", s.get(c"remoteUrl")?),
            ],
        )?,
    )
}
fn unchanged(f: L<'_>) -> Result<L<'_>> {
    let s = f.get(c"state")?;
    let at = iso(s, clock(s)?)?;
    let tag = etag(f.get(c"response")?)?;
    let tag = if tag.truthy()? {
        tag
    } else {
        f.get(c"storedEtag")?
    };
    if let Err(e) = disk::atomic(s, s.get(c"metaFile")?, persisted_meta(s, tag, at)?) {
        let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
        log(
            s,
            c"warn",
            text(
                s,
                &format!("pricing: meta write failed: {}", fold_string(message(e)?)?),
            )?,
        )?;
    }
    s.set(c"fetchedAt", at)?;
    s.set(c"lastError", null(s)?)?;
    s.set(c"lastStatCheckAt", clock(s)?)?;
    log(
        s,
        c"info",
        text(
            s,
            &format!(
                "pricing: remote catalog unchanged ({} priced models)",
                fold_string(s.get(c"index")?.get(c"pricedCount")?)?
            ),
        )?,
    )?;
    undef(s)
}
fn downloaded<'a>(f: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = f.get(c"state")?;
    let body = a[0];
    let catalog = match s.catch(|| json_call(s, c"parse", body))? {
        Some(v) => v,
        None => return Err(error_value(s, "remote payload is not JSON")?.throw_error()),
    };
    if !catalog.truthy()? || !object(catalog)? || catalog.is_array()? {
        return Err(error_value(s, "remote payload is not a provider catalog")?.throw_error());
    }
    let priced = count(catalog)?;
    if priced < 50. {
        return Err(error_value(
            s,
            &format!("remote payload rejected: only {priced} priced model(s)"),
        )?
        .throw_error());
    }
    let at = iso(s, clock(s)?)?;
    let tag = etag(f.get(c"response")?)?;
    let tag = if tag.truthy()? {
        tag
    } else {
        f.get(c"storedEtag")?
    };
    let mut persisted = true;
    let written = (|| -> Result<()> {
        disk::atomic(s, s.get(c"cacheFile")?, body)?;
        disk::atomic(s, s.get(c"metaFile")?, persisted_meta(s, tag, at)?)
    })();
    if let Err(e) = written {
        let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
        persisted = false;
        log(
            s,
            c"warn",
            text(
                s,
                &format!("pricing: cache write failed: {}", fold_string(message(e)?)?),
            )?,
        )?;
    }
    let file = s.get(c"cacheFile")?;
    disk::apply(
        s,
        catalog,
        text(s, "models.dev")?,
        file,
        disk::mtime(s, file)?,
        persisted,
    )?;
    s.set(c"lastError", null(s)?)?;
    s.set(c"lastStatCheckAt", clock(s)?)?;
    log(
        s,
        c"info",
        text(
            s,
            &format!(
                "pricing: refreshed {} priced models from {}{}",
                fold_string(s.get(c"index")?.get(c"pricedCount")?)?,
                fold_string(s.get(c"remoteUrl")?)?,
                if persisted {
                    ""
                } else {
                    " (cache not persisted)"
                }
            ),
        )?,
    )?;
    undef(s)
}
fn perform(s: L<'_>, force: bool) -> Result<L<'_>> {
    async_result(s, || {
        disk::ensure(s)?;
        let constructor = s.global()?.get(c"AbortController")?;
        let controller = if callable(constructor)? {
            constructor.construct(&[])?
        } else {
            null(s)?
        };
        let timer = if controller.truthy()? {
            call(
                s.global()?,
                c"setTimeout",
                &[
                    function(controller, "abort", 0, 0, |p, _| call(p, c"abort", &[]))?,
                    s.get(c"timeoutMs")?,
                ],
            )?
        } else {
            null(s)?
        };
        let f = fields(s, &[("state", s), ("timer", timer)])?;
        let fetched = async_result(f, || {
            let meta = disk::meta(s)?;
            let tag = if meta.truthy()?
                && meta.get(c"etag")?.kind()? == sys::ValueType::napi_string
                && meta.get(c"etag")?.truthy()?
            {
                meta.get(c"etag")?
            } else {
                null(s)?
            };
            f.set(c"storedEtag", tag)?;
            let headers = fields(s, &[("accept", text(s, "application/json")?)])?;
            if !force && tag.truthy()? {
                headers.set(c"if-none-match", tag)?;
            }
            let opts = fields(s, &[("headers", headers)])?;
            if controller.truthy()? {
                opts.set(c"signal", controller.get(c"signal")?)?;
            }
            s.get(c"fetch")?.call_plain(&[s.get(c"remoteUrl")?, opts])
        })?;
        let fetched = then(fetched, f, |f, a| {
            let s = f.get(c"state")?;
            let response = a[0];
            f.set(c"response", response)?;
            let code = s
                .global()?
                .get(c"Number")?
                .call_plain(&[if response.truthy()? {
                    response.get(c"status")?
                } else {
                    response
                }])?
                .number()?;
            if code == 304. {
                return unchanged(f);
            }
            if (response.truthy()? && response.get(c"ok")?.equals(flag(s, false)?)?)
                || (code.is_finite() && code >= 400.)
            {
                return Err(error_value(
                    s,
                    &format!(
                        "HTTP {}",
                        if code.is_finite() {
                            fold_string(num(s, code)?)?
                        } else {
                            "error".into()
                        }
                    ),
                )?
                .throw_error());
            }
            let body = if response.truthy()? && callable(response.get(c"text")?)? {
                call(response, c"text", &[])?
            } else {
                string(fallback(
                    if response.truthy()? {
                        response.get(c"body")?
                    } else {
                        response
                    },
                    "".into(),
                )?)?
            };
            then(body, f, downloaded)
        })?;
        let fetched = recover(fetched, f, |f, a| {
            let s = f.get(c"state")?;
            error_record(s, a[0])?;
            log(
                s,
                c"warn",
                text(
                    s,
                    &format!(
                        "pricing: refresh failed: {}",
                        fold_string(s.get(c"lastError")?)?
                    ),
                )?,
            )?;
            undef(s)
        })?;
        call(
            fetched,
            c"finally",
            &[function(f, "clearDeadline", 0, 0, |f, _| {
                if yes(f, c"timer")? {
                    call(f.global()?, c"clearTimeout", &[f.get(c"timer")?])?;
                }
                undef(f)
            })?],
        )
    })
}
pub(super) fn refresh<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let force = with_default(default_object(a[0])?.get(c"force")?, flag(s, false)?)?;
    if yes(s, c"inflight")? {
        return s.get(c"inflight");
    }
    let p = perform(s, force.truthy()?)?;
    let callback = function(s, "refreshComplete", 0, 0, |s, _| {
        s.set(c"inflight", null(s)?)?;
        status(s, &mut [])
    })?;
    let p = call(p, c"then", &[callback, callback])?;
    s.set(c"inflight", p)?;
    Ok(p)
}
fn safe_refresh(s: L<'_>) -> Result<L<'_>> {
    let v = refresh(s, &mut [fields(s, &[("force", flag(s, false)?)])?])?;
    recover(v, s, |s, _| undef(s))
}
fn unref(t: L<'_>) -> Result<()> {
    if t.truthy()? && callable(t.get(c"unref")?)? {
        call(t, c"unref", &[])?;
    }
    Ok(())
}
pub(super) fn start<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    disk::ensure(s)?;
    if yes(s, c"startTimer")? || yes(s, c"intervalTimer")? {
        return undef(s);
    }
    let fresh = if !s.get(c"source")?.is_string("models.dev")? || !yes(s, c"fetchedAt")? {
        false
    } else {
        let ms = call(s.global()?.get(c"Date")?, c"parse", &[s.get(c"fetchedAt")?])?.number()?;
        ms.is_finite() && (clock(s)?.number()? - ms) < s.get(c"refreshIntervalMs")?.number()?
    };
    if !fresh {
        let timer = call(
            s.global()?,
            c"setTimeout",
            &[
                function(s, "catchUp", 0, 0, |s, _| {
                    s.set(c"startTimer", null(s)?)?;
                    safe_refresh(s)
                })?,
                num(s, 30000.)?,
            ],
        )?;
        s.set(c"startTimer", timer)?;
        unref(timer)?;
    }
    let timer = call(
        s.global()?,
        c"setInterval",
        &[
            function(s, "refreshPrices", 0, 0, |s, _| safe_refresh(s))?,
            s.get(c"refreshIntervalMs")?,
        ],
    )?;
    s.set(c"intervalTimer", timer)?;
    unref(timer)?;
    undef(s)
}
pub(super) fn stop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    for (k, clear) in [
        (c"startTimer", c"clearTimeout"),
        (c"intervalTimer", c"clearInterval"),
    ] {
        if yes(s, k)? {
            call(s.global()?, clear, &[s.get(k)?])?;
            s.set(k, null(s)?)?;
        }
    }
    undef(s)
}
