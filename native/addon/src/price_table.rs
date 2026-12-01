//! Shared model-price catalog. Rust owns indices, source priority, refresh coalescing and timers.
mod disk;
mod index;
mod refresh;
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;
const FIRST: &[&str] = &[
    "anthropic",
    "openai",
    "google",
    "deepseek",
    "zhipuai",
    "zai",
    "moonshotai",
    "alibaba",
    "xai",
    "mistral",
    "minimax",
];
const URL: &str = "https://models.dev/api.json";
fn yes(p: L<'_>, k: &CStr) -> Result<bool> {
    p.optional(k)?.truthy()
}
fn list<'a>(p: L<'a>, a: &[L<'a>]) -> Result<L<'a>> {
    let out = array(p)?;
    call(out, c"push", a)?;
    Ok(out)
}
fn opt<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    if callable(p.optional(k)?)? {
        call(p, k, a)
    } else {
        undef(p)
    }
}
fn lower(v: L<'_>) -> Result<L<'_>> {
    call(v, c"toLowerCase", &[])
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(v, c"trim", &[])
}
fn finite(v: L<'_>) -> Result<bool> {
    call(v.global()?.get(c"Number")?, c"isFinite", &[v])?.truthy()
}
fn price(v: L<'_>) -> Result<L<'_>> {
    let kind = v.kind()?;
    let n = if kind == sys::ValueType::napi_number {
        v
    } else if kind == sys::ValueType::napi_string && trim(v)?.truthy()? {
        v.global()?.get(c"Number")?.call_plain(&[v])?
    } else {
        return null(v);
    };
    if finite(n)? && n.number()? >= 0. {
        Ok(n)
    } else {
        null(v)
    }
}
fn andprop<'a>(p: L<'a>, key: &CStr, field: &CStr) -> Result<L<'a>> {
    let v = p.optional(key)?;
    if v.truthy()? {
        p.get(key)?.get(field)
    } else {
        Ok(v)
    }
}
fn blended(cost: L<'_>) -> Result<L<'_>> {
    let input = price(if cost.truthy()? {
        cost.get(c"input")?
    } else {
        cost
    })?;
    let output = price(if cost.truthy()? {
        cost.get(c"output")?
    } else {
        cost
    })?;
    if input.nullish()? {
        Ok(output)
    } else if output.nullish()? {
        Ok(input)
    } else {
        num(cost, input.number()? * 0.75 + output.number()? * 0.25)
    }
}
fn normalize(id: L<'_>) -> Result<L<'_>> {
    let id = if id.nullish()? {
        text(id, "")?
    } else {
        string(id)?
    };
    let mut v = lower(trim(id)?)?;
    if !v.truthy()? {
        return Ok(v);
    }
    for pattern in [r"\[[^\]]*\]$", r":[^/:]*$"] {
        v = trim(call(
            v,
            c"replace",
            &[
                v.global()?
                    .get(c"RegExp")?
                    .construct(&[text(v, pattern)?])?,
                text(v, "")?,
            ],
        )?)?;
    }
    let slash = call(v, c"lastIndexOf", &[text(v, "/")?])?.number()?;
    if slash >= 0. {
        v = trim(call(v, c"slice", &[num(v, slash + 1.)?])?)?;
    }
    trim(call(
        v,
        c"replace",
        &[
            v.global()?
                .get(c"RegExp")?
                .construct(&[text(v, r"-(\d{8}|\d{4}-\d{2}-\d{2})$")?])?,
            text(v, "")?,
        ],
    )?)
}
fn values(p: L<'_>) -> Result<L<'_>> {
    call(
        p.global()?.get(c"Object")?,
        c"values",
        &[if p.truthy()? { p } else { fields(p, &[])? }],
    )
}
fn entries(p: L<'_>) -> Result<L<'_>> {
    call(
        p.global()?.get(c"Object")?,
        c"entries",
        &[if p.truthy()? { p } else { fields(p, &[])? }],
    )
}
fn count(catalog: L<'_>) -> Result<f64> {
    let mut count = 0.;
    values(catalog)?.for_each(|provider| {
        if !provider.truthy()? || !object(provider)? {
            return Ok(());
        }
        let models = provider.get(c"models")?;
        if !models.truthy()? || !object(models)? {
            return Ok(());
        }
        values(models)?.for_each(|model| {
            if model.truthy()? && object(model)? && !blended(model.get(c"cost")?)?.nullish()? {
                count += 1.;
            }
            Ok(())
        })
    })?;
    Ok(count)
}
fn path<'a>(p: L<'a>, key: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"ports")?.get(c"path")?, key, a)
}
fn expand<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    let v = string(fallback(v, "".into())?)?;
    if call(v, c"startsWith", &[text(v, "~")?])?.truthy()? {
        path(
            p,
            c"join",
            &[
                call(p.get(c"ports")?, c"homedir", &[])?,
                call(v, c"slice", &[num(v, 1.)?])?,
            ],
        )
    } else {
        Ok(v)
    }
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    p.get(c"now")?.call_plain(&[])
}
fn iso<'a>(p: L<'a>, time: L<'a>) -> Result<L<'a>> {
    call(
        p.global()?.get(c"Date")?.construct(&[time])?,
        c"toISOString",
        &[],
    )
}
fn log<'a>(s: L<'a>, level: &CStr, message: L<'a>) -> Result<()> {
    let logger = s.get(c"logger")?;
    let sink = logger.get(level)?;
    if callable(sink)? {
        sink.call_plain(&[message])?;
    }
    Ok(())
}
fn message(e: L<'_>) -> Result<L<'_>> {
    let m = e.optional(c"message")?;
    string(if m.truthy()? { m } else { e })
}
fn error_record<'a>(s: L<'a>, e: L<'a>) -> Result<()> {
    s.set(
        c"lastError",
        call(message(e)?, c"slice", &[num(s, 0.)?, num(s, 300.)?])?,
    )
}
fn status<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    s.catch(|| disk::ensure(s))?;
    let index = s.get(c"index")?;
    let at = s.get(c"fetchedAt")?;
    let ms = if at.truthy()? {
        call(s.global()?.get(c"Date")?, c"parse", &[at])?.number()?
    } else {
        f64::NAN
    };
    fields(
        s,
        &[
            ("source", s.get(c"source")?),
            ("fetchedAt", at),
            (
                "modelCount",
                if index.truthy()? {
                    index.get(c"modelCount")?
                } else {
                    num(s, 0.)?
                },
            ),
            (
                "providerCount",
                if index.truthy()? {
                    index.get(c"providers")?.get(c"size")?
                } else {
                    num(s, 0.)?
                },
            ),
            (
                "pricedCount",
                if index.truthy()? {
                    index.get(c"pricedCount")?
                } else {
                    num(s, 0.)?
                },
            ),
            (
                "stale",
                flag(
                    s,
                    !ms.is_finite()
                        || (clock(s)?.number()? - ms) > s.get(c"refreshIntervalMs")?.number()? * 2.,
                )?,
            ),
            ("lastError", s.get(c"lastError")?),
            ("refreshing", flag(s, yes(s, c"inflight")?)?),
            ("remoteUrl", s.get(c"remoteUrl")?),
        ],
    )?
    .freeze()
}
fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let s = fields(p, &[("ports", p)])?;
    // Keep default/getter evaluation order: fetch, fs, clock, paths, remote, intervals, logger.
    let fetch = opts.get(c"fetchImpl")?;
    s.set(
        c"fetch",
        if fetch.truthy()? {
            fetch
        } else {
            p.global()?.get(c"fetch")?
        },
    )?;
    s.set(c"fs", fallback(opts.get(c"fsImpl")?, V::Null)?)?;
    let now = if callable(opts.get(c"now")?)? {
        opts.get(c"now")?
    } else {
        p.global()?.get(c"Date")?.get(c"now")?
    };
    s.set(c"now", now)?;
    let cache = opts.get(c"cacheDir")?;
    let cache = if cache.truthy()? {
        cache
    } else {
        let env = p
            .get(c"process")?
            .get(c"env")?
            .get(c"MULTICC_PRICING_CACHE_DIR")?;
        if env.truthy()? {
            env
        } else {
            path(
                s,
                c"join",
                &[
                    call(p, c"homedir", &[])?,
                    text(p, ".multicc")?,
                    text(p, "pricing")?,
                ],
            )?
        }
    };
    s.set(c"cacheDir", expand(s, cache)?)?;
    let opencode = opts.get(c"opencodeCachePath")?;
    let opencode = if opencode.truthy()? {
        opencode
    } else {
        path(
            s,
            c"join",
            &[
                call(p, c"homedir", &[])?,
                text(p, ".cache")?,
                text(p, "opencode")?,
                text(p, "models.json")?,
            ],
        )?
    };
    s.set(c"opencodeCachePath", expand(s, opencode)?)?;
    let seed = opts.get(c"seedPath")?;
    s.set(
        c"seedPath",
        expand(
            s,
            if seed.truthy()? {
                seed
            } else {
                p.get(c"seedPath")?
            },
        )?,
    )?;
    s.set(c"remoteUrl", fallback(opts.get(c"remoteUrl")?, URL.into())?)?;
    for (k, n) in [(c"refreshIntervalMs", 43200000.), (c"timeoutMs", 20000.)] {
        s.set(
            k,
            if finite(opts.get(k)?)? {
                opts.get(k)?
            } else {
                num(s, n)?
            },
        )?;
    }
    let logger = opts.get(c"logger")?;
    s.set(
        c"logger",
        if logger.truthy()? {
            logger
        } else {
            fields(s, &[])?
        },
    )?;
    s.set(
        c"cacheFile",
        path(
            s,
            c"join",
            &[s.get(c"cacheDir")?, text(s, "models-dev.json")?],
        )?,
    )?;
    s.set(
        c"metaFile",
        path(s, c"join", &[s.get(c"cacheDir")?, text(s, "meta.json")?])?,
    )?;
    s.set(c"index", index::build(fields(s, &[])?)?)?;
    for k in [
        c"source",
        c"sourceFile",
        c"fetchedAt",
        c"lastError",
        c"inflight",
        c"startTimer",
        c"intervalTimer",
    ] {
        s.set(k, null(s)?)?;
    }
    for k in [c"sourceMtimeMs", c"lastStatCheckAt"] {
        s.set(k, num(s, 0.)?)?;
    }
    s.set(c"loaded", flag(s, false)?)?;
    s.set(c"persisted", flag(s, true)?)?;
    let api = defaulted_methods(
        s,
        &[
            ("lookup", 1, 2, index::lookup),
            ("lookupMany", 1, 1, |s, a| {
                let out = fields(s, &[])?;
                if a[0].is_array()? {
                    a[0].for_each(|m| {
                        if m.kind()? == sys::ValueType::napi_string && trim(m)?.truthy()? {
                            let key = trim(m)?;
                            out.set_key(key, index::lookup(s, &mut [key, undef(s)?])?)?;
                        }
                        Ok(())
                    })?;
                }
                Ok(out)
            }),
            ("status", 0, 0, status),
            ("refresh", 0, 1, refresh::refresh),
            ("search", 1, 2, index::search),
            ("start", 0, 0, refresh::start),
            ("stop", 0, 0, refresh::stop),
        ],
    )?;
    for k in [c"cacheFile", c"metaFile", c"refreshIntervalMs"] {
        api.set(k, s.get(k)?)?;
    }
    api.freeze()
}
#[napi]
pub fn price_table_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("createPriceTable", 0, 1, create),
            ("sharedPriceTable", 0, 0, |p, _| {
                if !yes(p, c"shared")? {
                    let shared = create(p, &mut [undef(p)?])?;
                    p.set(c"shared", shared)?;
                    if !p
                        .get(c"process")?
                        .get(c"env")?
                        .get(c"MULTICC_PRICE_TABLE_OFFLINE")?
                        .is_string("1")?
                    {
                        call(shared, c"start", &[])?;
                    }
                }
                p.get(c"shared")
            }),
            ("blendedPrice", 1, 1, |_, a| blended(a[0])),
            ("normalizeModelId", 1, 1, |_, a| normalize(a[0])),
        ],
    )?;
    let first = array(p)?;
    for name in FIRST {
        call(first, c"push", &[text(p, name)?])?;
    }
    out.set(c"FIRST_PARTY_PROVIDERS", first.freeze()?)?;
    out.set(c"DEFAULT_REMOTE_URL", text(p, URL)?)?;
    Ok(out.raw())
}
