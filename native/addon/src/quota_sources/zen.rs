use super::*;
const BASE: &str = "https://opencode.ai/zen/go/v1";
fn push_credential<'a>(out: L<'a>, seen: L<'a>, v: L<'a>) -> Result<()> {
    let raw = v.get(c"apiKey")?;
    let key = if raw.kind()? == sys::ValueType::napi_string {
        trim(raw)?
    } else {
        text(out, "")?
    };
    if !key.truthy()? || has(seen, key)? {
        return Ok(());
    }
    call(seen, c"add", &[key])?;
    push(out, copy(v, &[("apiKey", key)])?)
}
fn files<'a>(p: L<'a>, home: L<'a>, env: L<'a>, auth: bool) -> Result<L<'a>> {
    let items = if auth {
        vec![
            path_join(
                p,
                &[
                    home,
                    text(p, ".local")?,
                    text(p, "share")?,
                    text(p, "opencode")?,
                    text(p, "auth.json")?,
                ],
            )?,
            path_join(
                p,
                &[
                    home,
                    text(p, ".cache")?,
                    text(p, "opencode")?,
                    text(p, "auth.json")?,
                ],
            )?,
            env.get(c"OPENCODE_AUTH_FILE")?,
        ]
    } else {
        vec![
            env.get(c"OPENCODE_CONFIG_FILE")?,
            path_join(
                p,
                &[
                    home,
                    text(p, ".config")?,
                    text(p, "opencode")?,
                    text(p, "opencode.json")?,
                ],
            )?,
            path_join(
                p,
                &[
                    home,
                    text(p, ".config")?,
                    text(p, "opencode")?,
                    text(p, "opencode.jsonc")?,
                ],
            )?,
        ]
    };
    let out = array(p)?;
    for item in items {
        if item.truthy()? {
            push(out, item)?
        }
    }
    Ok(out)
}
fn read<'a>(p: L<'a>, file: L<'a>, jsonc: bool) -> Result<L<'a>> {
    let cached = p.get(c"files")?;
    if cached.undefined()? {
        return super::read_json(p, file, jsonc);
    }
    let raw = get(cached, file)?;
    if raw.undefined()? {
        return null(p);
    }
    let raw = if jsonc {
        replace(
            replace(raw, r"/\*[\s\S]*?\*/", "g", "")?,
            r"^\s*//.*$",
            "gm",
            "",
        )?
    } else {
        raw
    };
    Ok(p.catch(|| parse(raw))?.unwrap_or(null(p)?))
}
fn credentials<'a>(p: L<'a>, h: L<'a>, e: L<'a>, auth: bool) -> Result<L<'a>> {
    let out = array(p)?;
    let seen = set(p)?;
    files(p, h, e, auth)?.for_each_while(|file| {
        let parsed = if !auth && call(regex(file, r"\.jsonc$", "i")?, c"test", &[file])?.truthy()? {
            read(p, file, true)?
        } else {
            let first = read(p, file, false)?;
            if !auth && !first.truthy()? {
                read(p, file, true)?
            } else {
                first
            }
        };
        if !parsed.truthy()? || !object(parsed)? {
            return Ok(true);
        }
        let source = if auth {
            parsed
        } else {
            parsed.get(c"provider")?
        };
        if !source.truthy()? || !object(source)? {
            return Ok(true);
        }
        entries(source)?.for_each(|pair| {
            let id = pair.element(0)?;
            let entry = pair.element(1)?;
            if !entry.truthy()? || !object(entry)? {
                return Ok(());
            }
            let credential = if auth {
                if !call(regex(p, "opencode|zen", "i")?, c"test", &[id])?.truthy()? {
                    return Ok(());
                }
                let key = if entry.get(c"type")?.is_string("api")? {
                    let k = entry.get(c"key")?;
                    or(k.optional(c"apiKey")?, k.optional(c"key")?)?
                } else {
                    or(entry.get(c"access")?, entry.get(c"apiKey")?)?
                };
                fields(
                    p,
                    &[
                        ("apiKey", key),
                        ("baseUrl", null(p)?),
                        ("source", cat(p, &[text(p, "auth.json:")?, id])?),
                        ("expiresAt", finite_number(entry.get(c"expiry")?)?),
                    ],
                )?
            } else {
                let options = entry.get(c"options")?;
                if !options.truthy()? || !object(options)? {
                    return Ok(());
                }
                let base = options.get(c"baseURL")?;
                let base = if base.kind()? == sys::ValueType::napi_string {
                    trim(base)?
                } else {
                    text(p, "")?
                };
                let accepted = if base.truthy()? {
                    call(regex(p, r"opencode\.ai/zen", "i")?, c"test", &[base])?.truthy()?
                } else {
                    call(regex(p, "opencode|zen", "i")?, c"test", &[id])?.truthy()?
                };
                if !accepted {
                    return Ok(());
                }
                fields(
                    p,
                    &[
                        ("apiKey", options.get(c"apiKey")?),
                        ("baseUrl", or(base, null(p)?)?),
                        ("source", cat(p, &[text(p, "opencode.json:")?, id])?),
                        ("expiresAt", null(p)?),
                    ],
                )?
            };
            push_credential(out, seen, credential)
        })?;
        Ok(length(out)? == 0)
    })?;
    Ok(out)
}
fn discovery_context<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    let e = or(options.get(c"env")?, env(p)?)?;
    let h = or(
        options.get(c"home")?,
        or(e.get(c"HOME")?, or(e.get(c"USERPROFILE")?, home(p)?)?)?,
    )?;
    ctx(p, &[("env", e), ("home", h)])
}
fn discover(p: L<'_>) -> Result<L<'_>> {
    let e = p.get(c"env")?;
    let h = p.get(c"home")?;
    let out = array(p)?;
    let seen = set(p)?;
    let key = e.get(c"OPENCODE_ZEN_API_KEY")?;
    let key = if key.kind()? == sys::ValueType::napi_string {
        trim(key)?
    } else {
        text(p, "")?
    };
    if key.truthy()? {
        let base = e.get(c"OPENCODE_ZEN_BASE_URL")?;
        let base = if base.kind()? == sys::ValueType::napi_string {
            or(trim(base)?, null(p)?)?
        } else {
            null(p)?
        };
        push_credential(
            out,
            seen,
            fields(
                p,
                &[
                    ("apiKey", key),
                    ("baseUrl", base),
                    ("source", text(p, "env")?),
                    ("expiresAt", null(p)?),
                ],
            )?,
        )?;
    }
    for auth in [true, false] {
        credentials(p, h, e, auth)?.for_each(|v| push_credential(out, seen, v))?;
    }
    Ok(out)
}
fn discover_async(p: L<'_>) -> Result<L<'_>> {
    let cache = map(p)?;
    p.set(c"files", cache)?;
    let jobs = array(p)?;
    for auth in [true, false] {
        files(p, p.get(c"home")?, p.get(c"env")?, auth)?.for_each(|file| {
            let state = ctx(p, &[("file", file), ("cache", cache)])?;
            let job = then(
                invoke(
                    ports(p)?.get(c"fsAsync")?,
                    c"readFile",
                    &[file, text(p, "utf8")?],
                )?,
                state,
                |p, a| {
                    put(p.get(c"cache")?, p.get(c"file")?, a[0])?;
                    undef(p)
                },
            )?;
            push(jobs, recover(job, state, |p, _| undef(p))?)
        })?;
    }
    then(all(jobs)?, p, |p, _| discover(p))
}
fn urls(v: L<'_>) -> Result<L<'_>> {
    let out = array(v)?;
    for base in [v.optional(c"baseUrl")?, text(v, BASE)?] {
        if base.kind()? != sys::ValueType::napi_string {
            continue;
        }
        let base = replace(base, r"/+$", "", "")?;
        if !base.truthy()? {
            continue;
        }
        let u = cat(v, &[base, text(v, "/usage")?])?;
        if !contains(out, u)? {
            push(out, u)?
        }
    }
    Ok(out)
}
fn normalize<'a>(payload: L<'a>, at: L<'a>) -> Result<L<'a>> {
    let u = payload.optional(c"usage")?;
    if !u.truthy()? || !object(u)? {
        return null(payload);
    }
    let out = obj(payload)?;
    let mut any = false;
    for key in [c"rolling", c"weekly", c"monthly"] {
        let raw = u.get(key)?;
        let row = if raw.truthy()? && object(raw)? {
            let percent = finite_number(raw.get(c"percent")?)?;
            if percent.nullish()? {
                null(payload)?
            } else {
                any = true;
                let time = raw.get(c"resetsAt")?;
                let stamp = if time.kind()? == sys::ValueType::napi_string {
                    finite_number(call(time.global()?.get(c"Date")?, c"parse", &[time])?)?
                } else {
                    null(payload)?
                };
                let st = raw.get(c"status")?;
                fields(
                    payload,
                    &[
                        (
                            "status",
                            if st.kind()? == sys::ValueType::napi_string && st.truthy()? {
                                st
                            } else {
                                text(payload, "ok")?
                            },
                        ),
                        ("usagePercent", percent),
                        (
                            "resetInSec",
                            if stamp.nullish()? {
                                null(payload)?
                            } else {
                                num(
                                    payload,
                                    ((stamp.number()? - at.number()?) / 1000. + 0.5)
                                        .floor()
                                        .max(0.),
                                )?
                            },
                        ),
                        ("resetsAt", stamp),
                    ],
                )?
            }
        } else {
            null(payload)?
        };
        out.set(key, row)?;
    }
    out.set(c"useBalance", null(payload)?)?;
    if any {
        Ok(out)
    } else {
        null(payload)
    }
}
fn rejected<'a>(p: L<'a>, message: L<'a>) -> Result<L<'a>> {
    push(
        p.get(c"rejections")?,
        cat(p, &[p.get(c"url")?, text(p, ": ")?, message])?,
    )?;
    next(p, &mut [])
}
fn next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let attempts = p.get(c"attempts")?;
    let index = p.get(c"index")?.number()? as u32;
    if index >= length(attempts)? {
        let reasons = join(slice(p.get(c"rejections")?, 0., Some(3.))?, "；")?;
        return fields(p,&[("status",text(p,"no_auth")?),("source",text(p,"zen-api")?),("error",text(p,&format!("opencode Zen API key 被拒或未找到用量（{}）。请在 opencode.ai 控制台重新生成 Zen/Go key，或更新 ~/.config/opencode/opencode.json 里的 apiKey。",strv(or(reasons,text(p,"无候选端点")?)?)?))?)]);
    }
    p.set(c"index", num(p, index as f64 + 1.)?)?;
    let attempt = attempts.element(index)?;
    p.set(c"url", attempt.get(c"url")?)?;
    p.set(c"credential", attempt.get(c"credential")?)?;
    let init = fields(
        p,
        &[(
            "headers",
            fields(
                p,
                &[
                    (
                        "Authorization",
                        cat(
                            p,
                            &[
                                text(p, "Bearer ")?,
                                attempt.get(c"credential")?.get(c"apiKey")?,
                            ],
                        )?,
                    ),
                    ("Accept", text(p, "application/json")?),
                ],
            )?,
        )],
    )?;
    let job = fetch(
        p,
        p.get(c"url")?,
        init,
        p.get(c"timeout")?,
        p.get(c"fetch")?,
    )?;
    let job = then(job, p, |p, a| fields(p, &[("response", a[0])]))?;
    let job = recover(job, p, |p, a| {
        fields(
            p,
            &[(
                "failure",
                or(a[0].optional(c"message")?, text(p, "request failed")?)?,
            )],
        )
    })?;
    then(job, p, |p, a| {
        let failure = a[0].get(c"failure")?;
        if !failure.undefined()? {
            return rejected(p, failure);
        }
        let res = a[0].get(c"response")?;
        if res.get(c"status")?.is_number(401.)?
            || res.get(c"status")?.is_number(403.)?
            || !res.get(c"ok")?.truthy()?
        {
            return rejected(p, cat(p, &[text(p, "HTTP ")?, res.get(c"status")?])?);
        }
        let parsed = then(invoke(res, c"json", &[])?, p, |p, a| {
            fields(p, &[("payload", a[0])])
        })?;
        let parsed = recover(parsed, p, |p, _| fields(p, &[("failed", flag(p, true)?)]))?;
        then(parsed, p, |p, a| {
            if a[0].get(c"failed")?.truthy()? {
                return rejected(p, text(p, "non-JSON body")?);
            }
            let usage = normalize(a[0].get(c"payload")?, p.get(c"at")?)?;
            if !usage.truthy()? {
                return rejected(p, text(p, "no usage windows in response")?);
            }
            fields(
                p,
                &[
                    ("status", text(p, "ok")?),
                    (
                        "source",
                        cat(
                            p,
                            &[text(p, "zen-api:")?, p.get(c"credential")?.get(c"source")?],
                        )?,
                    ),
                    ("url", p.get(c"url")?),
                    ("fetchedAt", p.get(c"at")?),
                    ("usage", usage),
                ],
            )
        })
    })
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let out = defaulted_methods(
        p,
        &[
            ("discoverZenCredentials", 0, 1, |p, a| {
                discover(discovery_context(p, a[0])?)
            }),
            ("credentialsFromAuthJson", 2, 2, |p, a| {
                credentials(p, a[0], a[1], true)
            }),
            ("credentialsFromConfigJson", 2, 2, |p, a| {
                credentials(p, a[0], a[1], false)
            }),
            ("usageUrlsFor", 1, 1, |_, a| urls(a[0])),
            ("normalizeUsage", 2, 2, |_, a| normalize(a[0], a[1])),
            ("fetchZenGoUsage", 0, 1, |p, a| {
                let o = default_object(a[0])?;
                let p = ctx(p, &[("options", o)])?;
                async_result(p, || {
                    let creds = o.get(c"credentials")?;
                    let job = if creds.is_array()? {
                        resolved(creds)?
                    } else {
                        discover_async(discovery_context(p, o)?)?
                    };
                    then(job, p, |p, a| {
                        let credentials = a[0];
                        if length(credentials)? == 0 {
                            return null(p);
                        }
                        let o = p.get(c"options")?;
                        let at = finite_number(o.get(c"now")?)?;
                        p.set(c"at", if at.nullish()? { date_now(p)? } else { at })?;
                        let timeout = finite_number(o.get(c"timeoutMs")?)?;
                        p.set(
                            c"timeout",
                            if timeout.nullish()? {
                                env_number(p, c"OPENCODE_QUOTA_TIMEOUT_MS", 10000.)?
                            } else {
                                timeout
                            },
                        )?;
                        p.set(
                            c"fetch",
                            or(o.get(c"fetch")?, ports(p)?.get(c"outboundFetch")?)?,
                        )?;
                        p.set(c"index", num(p, 0.)?)?;
                        p.set(c"rejections", array(p)?)?;
                        let attempts = array(p)?;
                        credentials.for_each(|c| {
                            urls(c)?.for_each(|url| {
                                push(attempts, fields(p, &[("credential", c), ("url", url)])?)
                            })
                        })?;
                        p.set(c"attempts", attempts)?;
                        next(p, &mut [])
                    })
                })
            }),
        ],
    )?;
    out.set(c"DEFAULT_ZEN_BASE_URL", text(p, BASE)?)?;
    Ok(out)
}
