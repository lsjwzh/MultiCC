//! Per-account CLI refresh ownership. Promise continuations preserve the shared
//! credential-reader lock, and never clear a rotated slot before persistence.
use crate::host_api::*;
use multicc_core::claude_account_refresh as domain;
use napi_derive::napi;

fn host(s: L<'_>) -> Result<L<'_>> {
    s.get(c"host")
}
fn outcome<'a>(s: L<'a>, name: &str) -> Result<L<'a>> {
    fields(s, &[("outcome", text(s, name)?)])
}
fn absent(s: L<'_>) -> Result<L<'_>> {
    fields(
        s,
        &[("ok", flag(s, false)?), ("reason", text(s, "absent")?)],
    )
}
fn service<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    text(s, &domain::service(&fold_string(a[0])?))
}
fn phase<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    num(
        s,
        domain::phase(&fold_string(a[0])?, a[1].explicit_number()?),
    )
}
fn jitter<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let math = s.global()?.get(c"Math")?;
    let ratio = with_default(a[1], num(s, 0.15)?)?;
    let random = if a[2].undefined()? {
        call(math, c"random", &[])?
    } else {
        a[2]
    };
    let spread = call(math, c"round", &[num(s, a[0].number()? * ratio.number()?)?])?.number()?;
    let offset = call(
        math,
        c"round",
        &[num(s, (random.explicit_number()? * 2. - 1.) * spread)?],
    )?;
    // Use JS addition to preserve the public helper's string coercion.
    let sum = if a[0].kind()? == sys::ValueType::napi_string {
        text(s, &(fold_string(a[0])? + &fold_string(offset)?))?
    } else {
        num(s, a[0].number()? + offset.number()?)?
    };
    call(math, c"max", &[num(s, 1000.)?, sum])
}
fn user<'a>(h: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let env = with_default(a[0], h.get(c"process")?.get(c"env")?)?;
    let value = h
        .catch(|| {
            let v = env.get(c"USER")?;
            if v.truthy()? {
                Ok(v)
            } else {
                h.get(c"username")?.call_plain(&[])
            }
        })?
        .unwrap_or(text(h, "")?);
    if domain::valid_user(&fold_string(value)?) {
        Ok(value)
    } else {
        text(h, "claude-code-user")
    }
}
fn slot_run<'a>(s: L<'a>, args: L<'a>, input: L<'a>) -> Result<L<'a>> {
    let options = fields(s, &[("timeoutMs", num(s, 10000.)?)])?;
    if !input.undefined()? {
        options.set(c"input", input)?;
    }
    s.get(c"run")?
        .call_plain(&[text(s, "security")?, args, options])
}
fn strings<'a>(s: L<'a>, words: &[&str]) -> Result<L<'a>> {
    s.from_value(&V::Array(words.iter().map(|v| V::from(*v)).collect()))
}
fn slot_args<'a>(s: L<'a>, verb: &str) -> Result<L<'a>> {
    let a = strings(s, &[verb, "-a"])?;
    call(
        a,
        c"push",
        &[s.get(c"user")?, text(s, "-s")?, s.get(c"service")?],
    )?;
    Ok(a)
}
fn slot_read<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        if s.get(c"darwin")?.truthy()? {
            let args = slot_args(s, "find-generic-password")?;
            call(args, c"push", &[text(s, "-w")?])?;
            then(slot_run(s, args, undef(s)?)?, s, |s, a| {
                if a[0].get(c"code")?.is_number(0.)? {
                    host(s)?
                        .get(c"parseCredentials")?
                        .call_plain(&[a[0].get(c"stdout")?])
                } else {
                    absent(s)
                }
            })
        } else {
            let read = host(s)?
                .get(c"fs")?
                .get(c"readFile")?
                .call_plain(&[s.get(c"file")?, text(s, "utf8")?])?;
            let read = then(read, s, |s, a| {
                host(s)?.get(c"parseCredentials")?.call_plain(&[a[0]])
            })?;
            recover(read, s, |s, _| absent(s))
        }
    })
}
fn slot_write<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        if s.get(c"darwin")?.truthy()? {
            let json = fold_string(json_call(s, c"stringify", a[0])?)?;
            let hex: String = json.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
            let line = format!(
                "add-generic-password -U -a \"{}\" -s \"{}\" -X \"{}\"\n",
                fold_string(s.get(c"user")?)?,
                fold_string(s.get(c"service")?)?,
                hex
            );
            let (args, input) = if line.encode_utf16().count() <= 4000 {
                (strings(s, &["-i"])?, text(s, &line)?)
            } else {
                let args = strings(s, &["add-generic-password", "-U", "-a"])?;
                call(
                    args,
                    c"push",
                    &[
                        s.get(c"user")?,
                        text(s, "-s")?,
                        s.get(c"service")?,
                        text(s, "-X")?,
                        text(s, &hex)?,
                    ],
                )?;
                (args, undef(s)?)
            };
            then(slot_run(s, args, input)?, s, |s, a| {
                flag(s, a[0].get(c"code")?.is_number(0.)?)
            })
        } else {
            let security = host(s)?.get(c"security")?;
            call(security, c"ensurePrivateDir", &[s.get(c"dir")?])?;
            call(security, c"atomicWriteJson", &[s.get(c"file")?, a[0]])?;
            call(security, c"secureFile", &[s.get(c"file")?])?;
            flag(s, true)
        }
    })
}
fn slot_remove<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        let job = if s.get(c"darwin")?.truthy()? {
            slot_run(s, slot_args(s, "delete-generic-password")?, undef(s)?)?
        } else {
            call(
                host(s)?.get(c"fs")?,
                c"rm",
                &[s.get(c"file")?, fields(s, &[("force", flag(s, true)?)])?],
            )?
        };
        then(job, s, |s, _| undef(s))
    })
}
fn create_slot<'a>(h: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = a[0];
    let dir = o.get(c"configDir")?;
    let platform = with_default(o.get(c"platform")?, h.get(c"process")?.get(c"platform")?)?;
    let account = if o.get(c"user")?.undefined()? {
        user(h, &mut [undef(h)?])?
    } else {
        o.get(c"user")?
    };
    let s = fields(
        h,
        &[
            ("host", h),
            ("dir", dir),
            (
                "file",
                call(
                    h.get(c"path")?,
                    c"join",
                    &[dir, text(h, ".credentials.json")?],
                )?,
            ),
            ("service", service(h, &mut [dir])?),
            ("darwin", flag(h, platform.is_string("darwin")?)?),
            ("user", account),
            ("run", with_default(o.get(c"run")?, h.get(c"run")?)?),
        ],
    )?;
    let api = methods(
        s,
        &[
            ("read", 0, slot_read),
            ("write", 1, slot_write),
            ("remove", 0, slot_remove),
        ],
    )?;
    api.set(
        c"service",
        if platform.is_string("darwin")? {
            s.get(c"service")?
        } else {
            null(s)?
        },
    )?;
    Ok(api)
}
fn slot<'a>(s: L<'a>, dir: L<'a>) -> Result<L<'a>> {
    create_slot(
        host(s)?,
        &mut [fields(
            s,
            &[
                ("configDir", dir),
                ("platform", s.get(c"platform")?),
                ("run", s.get(c"run")?),
                ("user", s.get(c"user")?),
            ],
        )?],
    )
}
fn log<'a>(s: L<'a>, level: &std::ffi::CStr, event: &str, detail: L<'a>) -> Result<()> {
    call(s.get(c"logger")?, level, &[text(s, event)?, detail])?;
    Ok(())
}
fn make_refresher<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let factory = s.get(c"makeRefresher")?;
    if callable(factory)? {
        return factory.call_plain(&[id]);
    }
    let dir = call(s.get(c"accounts")?, c"claudeHomeDir", &[id])?;
    let o = s.get(c"options")?;
    let config = pick(
        o,
        &[
            c"claudeBin",
            c"cooldownMs",
            c"deferCooldownMs",
            c"parkAfterFailures",
            c"maxCooldownMs",
        ],
    )?;
    for key in [c"logger", c"run", c"now", c"platform", c"bufferMs"] {
        config.set(key, s.get(key)?)?;
    }
    let threshold = o.get(c"probeThresholdMs")?;
    config.set(
        c"probeThresholdMs",
        if threshold.nullish()? {
            num(s, 300000.)?
        } else {
            threshold
        },
    )?;
    config.set(c"keychainService", service(s, &mut [dir])?)?;
    config.set(
        c"credentialsFile",
        call(
            host(s)?.get(c"path")?,
            c"join",
            &[dir, text(s, ".credentials.json")?],
        )?,
    )?;
    config.set(c"health", fallback(o.get(c"health")?, V::Null)?)?;
    config.set(c"healthKey", id)?;
    config.set(
        c"isEnabled",
        function(s, "isEnabled", 0, 0, |s, _| flag(s, true))?,
    )?;
    let env = spread(o.get(c"extraEnv")?)?;
    env.set(c"CLAUDE_CONFIG_DIR", dir)?;
    env.set(c"CLAUDE_SECURESTORAGE_CONFIG_DIR", null(s)?)?;
    config.set(c"extraEnv", env)?;
    host(s)?.get(c"createRefresher")?.call_plain(&[config])
}
fn exclusive<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let locks = s.get(c"locks")?;
    let id = a[0];
    let prev = call(locks, c"get", &[id])?;
    let prev = if prev.truthy()? {
        prev
    } else {
        resolved(undef(s)?)?
    };
    let next = then(prev, a[1], |f, _| f.call_plain(&[]))?;
    let noop = function(s, "settled", 0, 0, |s, _| undef(s))?;
    let tail = call(next, c"then", &[noop, noop])?;
    call(locks, c"set", &[id, tail])?;
    let ctx = fields(s, &[("locks", locks), ("id", id), ("tail", tail)])?;
    then(tail, ctx, |c, _| {
        if call(c.get(c"locks")?, c"get", &[c.get(c"id")?])?.equals(c.get(c"tail")?)? {
            call(c.get(c"locks")?, c"delete", &[c.get(c"id")?])?;
        }
        undef(c)
    })?;
    Ok(next)
}
fn iso<'a>(s: L<'a>, value: L<'a>) -> Result<L<'a>> {
    call(
        s.global()?.get(c"Date")?.construct(&[value])?,
        c"toISOString",
        &[],
    )
}
fn adopt<'a>(c: L<'a>, cred: L<'a>) -> Result<()> {
    let s = c.get(c"state")?;
    let expiry = cred.get(c"expiresAt")?;
    let data = fields(
        s,
        &[
            ("access_token", cred.get(c"accessToken")?),
            (
                "refresh_token",
                fallback(cred.get(c"refreshToken")?, "".into())?,
            ),
            (
                "expired",
                if expiry.nullish()? {
                    text(s, "")?
                } else {
                    iso(s, expiry)?
                },
            ),
            ("last_refresh", iso(s, now(s)?)?),
        ],
    )?;
    if cred.get(c"scopes")?.truthy()? {
        data.set(c"scopes", cred.get(c"scopes")?)?;
    }
    if cred.get(c"subscriptionType")?.truthy()? {
        data.set(c"subscription_type", cred.get(c"subscriptionType")?)?;
    }
    call(
        s.get(c"accounts")?,
        c"writeClaudeCredential",
        &[c.get(c"id")?, data],
    )?;
    Ok(())
}
fn newer<'a>(c: L<'a>, cred: L<'a>) -> Result<bool> {
    Ok(cred.get(c"ok")?.truthy()?
        && !cred.get(c"accessToken")?.equals(c.get(c"accessToken")?)?
        && !cred.get(c"expiresAt")?.nullish()?
        && cred.get(c"expiresAt")?.number()? > c.get(c"expiresAt")?.number()?)
}
fn adopted<'a>(c: L<'a>, recovered: bool) -> Result<L<'a>> {
    c.set(c"recovered", flag(c, recovered)?)?;
    then(call(c.get(c"slot")?, c"remove", &[])?, c, |c, _| {
        let s = c.get(c"state")?;
        let recovered = c.get(c"recovered")?.truthy()?;
        let detail = fields(c, &[("accountId", c.get(c"id")?)])?;
        let result = outcome(c, if recovered { "recovered" } else { "refreshed" })?;
        if !recovered {
            let step = fallback(c.get(c"result")?.get(c"step")?, V::Null)?;
            detail.set(c"step", step)?;
            detail.set(c"reason", c.get(c"reason")?)?;
            result.set(c"step", step)?;
        }
        log(
            s,
            c"info",
            if recovered {
                "claude_account_cli_refresh_recovered"
            } else {
                "claude_account_cli_refreshed"
            },
            detail,
        )?;
        Ok(result)
    })
}
fn after_check<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    c.set(
        c"result",
        if a[0].truthy()? {
            a[0]
        } else {
            fields(c, &[])?
        },
    )?;
    then(call(c.get(c"slot")?, c"read", &[])?, c, |c, a| {
        let after = a[0];
        if newer(c, after)? {
            adopt(c, after)?;
            return adopted(c, false);
        }
        let result = c.get(c"result")?;
        let out = fields(
            c,
            &[
                (
                    "outcome",
                    fallback(result.get(c"outcome")?, "failed".into())?,
                ),
                ("detail", fallback(result.get(c"detail")?, V::Null)?),
            ],
        )?;
        if !after.get(c"ok")?.truthy()?
            || after
                .get(c"refreshToken")?
                .equals(c.get(c"refreshToken")?)?
        {
            then(call(c.get(c"slot")?, c"remove", &[])?, out, constant)
        } else {
            Ok(out)
        }
    })
}
fn after_left<'a>(c: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if newer(c, a[0])? {
        adopt(c, a[0])?;
        return adopted(c, true);
    }
    let data = c.get(c"data")?;
    let scopes = data.get(c"scopes")?;
    let scopes = if scopes.is_array()? && scopes.get(c"length")?.number()? > 0. {
        scopes
    } else {
        call(
            c.global()?.get(c"Array")?,
            c"from",
            &[host(c.get(c"state")?)?.get(c"scopes")?],
        )?
    };
    let oauth = fields(
        c,
        &[
            ("accessToken", c.get(c"accessToken")?),
            ("refreshToken", c.get(c"refreshToken")?),
            ("expiresAt", c.get(c"expiresAt")?),
            ("scopes", scopes),
            (
                "subscriptionType",
                fallback(data.get(c"subscription_type")?, V::Null)?,
            ),
        ],
    )?;
    then(
        call(
            c.get(c"slot")?,
            c"write",
            &[fields(c, &[("claudeAiOauth", oauth)])?],
        )?,
        c,
        |c, a| {
            if !a[0].truthy()? {
                return outcome(c, "slot_write_failed");
            }
            let job = async_result(c, || {
                call(c.get(c"refresher")?, c"check", &[c.get(c"reason")?])
            })?;
            let job = recover(job, c, |c, a| {
                fields(
                    c,
                    &[
                        ("outcome", text(c, "failed")?),
                        ("error", a[0].get(c"message")?),
                    ],
                )
            })?;
            then(job, c, after_check)
        },
    )
}
fn trimmed(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        call(v, c"trim", &[])
    } else {
        text(v, "")
    }
}
fn check(c: L<'_>) -> Result<L<'_>> {
    let s = c.get(c"state")?;
    let id = c.get(c"id")?;
    let data = call(s.get(c"accounts")?, c"readClaudeCredential", &[id])?;
    let data = if data.truthy()? {
        data
    } else {
        fields(s, &[])?
    };
    if host(s)?
        .get(c"isCliCopy")?
        .call_plain(&[data.get(c"source")?])?
        .truthy()?
    {
        return outcome(s, "cli_copy");
    }
    let access = trimmed(data.get(c"access_token")?)?;
    let refresh = trimmed(data.get(c"refresh_token")?)?;
    if !access.truthy()? || !refresh.truthy()? {
        return outcome(s, "needs-login");
    }
    let expiry = call(
        s.global()?.get(c"Date")?,
        c"parse",
        &[fallback(data.get(c"expired")?, "".into())?],
    )?;
    let expires = expiry.number()?;
    if !expires.is_finite() {
        return outcome(s, "no-expiry");
    }
    if expires - now(s)?.number()? > s.get(c"bufferMs")?.number()? {
        return outcome(s, "fresh");
    }
    let refreshers = s.get(c"refreshers")?;
    if !call(refreshers, c"has", &[id])?.truthy()? {
        call(refreshers, c"set", &[id, make_refresher(s, id)?])?;
    }
    let refresher = call(refreshers, c"get", &[id])?;
    let status = call(refresher, c"status", &[])?;
    let parked = status.get(c"parked")?;
    if parked.truthy()? {
        let parked_expiry = fallback(
            num(s, parked.get(c"credentialExpiresAt")?.explicit_number()?)?,
            V::Number(0.),
        )?;
        if parked_expiry.number()? > 0. && expires > parked_expiry.number()? {
            log(
                s,
                c"info",
                "claude_account_cli_refresh_renewed",
                fields(
                    s,
                    &[
                        ("accountId", id),
                        ("parkedExpiry", parked_expiry),
                        ("expiresAt", expiry),
                    ],
                )?,
            )?;
        } else {
            let window = status.get(c"window")?;
            let probes = if window.optional(c"expiresAt")?.equals(expiry)? {
                window.get(c"probes")?
            } else {
                num(s, 0.)?
            };
            let plan = fields(
                s,
                &[
                    ("now", now(s)?),
                    ("expiresAt", expiry),
                    ("hasRefreshToken", flag(s, true)?),
                    (
                        "refreshExpiresAt",
                        fallback(
                            num(s, data.get(c"refreshTokenExpiresAt")?.explicit_number()?)?,
                            V::Null,
                        )?,
                    ),
                    (
                        "postExpiryAttemptedFor",
                        fallback(
                            status
                                .get(c"postExpiryAttempt")?
                                .optional(c"credentialExpiresAt")?,
                            V::Null,
                        )?,
                    ),
                    ("parked", flag(s, true)?),
                    (
                        "parkedFailureClass",
                        fallback(parked.get(c"failureClass")?, V::Null)?,
                    ),
                    ("probes", probes),
                    (
                        "maxProbes",
                        if status.get(c"maxProbesPerWindow")?.truthy()? {
                            status.get(c"maxProbesPerWindow")?
                        } else {
                            host(s)?.get(c"maxProbes")?
                        },
                    ),
                    ("force", flag(s, false)?),
                ],
            )?;
            if !host(s)?
                .get(c"planExpired")?
                .call_plain(&[plan, s.get(c"logger")?])?
                .optional(c"recoverParked")?
                .truthy()?
            {
                return fields(
                    s,
                    &[
                        ("outcome", text(s, "parked")?),
                        ("detail", fallback(parked.get(c"failureClass")?, V::Null)?),
                    ],
                );
            }
        }
    }
    let retry = status.get(c"retryAfter")?;
    if retry.truthy()? && retry.number()? > now(s)?.number()? {
        return fields(
            s,
            &[
                ("outcome", text(s, "cooldown")?),
                ("retryInMs", num(s, retry.number()? - now(s)?.number()?)?),
            ],
        );
    }
    let stamps = s.get(c"lastSlotAt")?;
    let gap = s.get(c"minCheckGapMs")?.number()?;
    if !call(stamps, c"has", &[id])?.truthy()? {
        call(
            stamps,
            c"set",
            &[
                id,
                num(
                    s,
                    now(s)?.number()? - gap + domain::phase(&fold_string(id)?, gap),
                )?,
            ],
        )?;
    }
    let since = now(s)?.number()? - call(stamps, c"get", &[id])?.number()?;
    let reason = c.get(c"reason")?;
    if (reason.is_string("periodic")?
        || reason.is_string("boot")?
        || reason.is_string("read-miss")?)
        && since < gap
    {
        return fields(
            s,
            &[
                ("outcome", text(s, "staggered")?),
                ("retryInMs", num(s, gap - since)?),
            ],
        );
    }
    call(stamps, c"set", &[id, now(s)?])?;
    let dir = call(s.get(c"accounts")?, c"claudeHomeDir", &[id])?;
    call(host(s)?.get(c"security")?, c"ensurePrivateDir", &[dir])?;
    let slot = slot(s, dir)?;
    for (key, value) in [
        (c"data", data),
        (c"accessToken", access),
        (c"refreshToken", refresh),
        (c"expiresAt", expiry),
        (c"refresher", refresher),
        (c"slot", slot),
    ] {
        c.set(key, value)?;
    }
    then(call(slot, c"read", &[])?, c, after_left)
}
fn check_account<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = fields(
        s,
        &[
            ("state", s),
            ("id", a[0]),
            ("reason", with_default(a[1], text(s, "manual")?)?),
        ],
    )?;
    exclusive(
        s,
        &mut [
            a[0],
            function(ctx, "checkAccount", 0, 0, |c, _| {
                async_result(c, || check(c))
            })?,
        ],
    )
}

fn sweep_next<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"state")?;
    let names = c.get(c"names")?;
    let mut index = c.get(c"index")?.number()? as u32;
    while index < names.get(c"length")?.number()? as u32 {
        let name = names.element(index)?;
        index += 1;
        c.set(c"index", num(c, index as f64)?)?;
        let name_text = fold_string(name)?;
        let Some(id) = domain::orphan_id(&name_text) else {
            continue;
        };
        let path = host(s)?.get(c"path")?;
        let file = call(
            path,
            c"join",
            &[c.get(c"base")?, text(c, &format!("{id}.json"))?],
        )?;
        c.set(c"dir", call(path, c"join", &[c.get(c"base")?, name])?)?;
        let exists = async_result(c, || call(host(s)?.get(c"fs")?, c"access", &[file]))?;
        let exists = then(exists, c, |c, _| flag(c, true))?;
        let exists = recover(exists, c, |c, _| flag(c, false))?;
        return then(exists, c, |c, a| {
            if a[0].truthy()? {
                return sweep_next(c, &mut []);
            }
            let s = c.get(c"state")?;
            let removed = async_result(c, || call(slot(s, c.get(c"dir")?)?, c"remove", &[]))?;
            let removed = recover(removed, c, |c, _| undef(c))?;
            let removed = then(removed, c, |c, _| {
                call(
                    host(c.get(c"state")?)?.get(c"fs")?,
                    c"rm",
                    &[
                        c.get(c"dir")?,
                        fields(
                            c,
                            &[("recursive", flag(c, true)?), ("force", flag(c, true)?)],
                        )?,
                    ],
                )
            })?;
            then(removed, c, sweep_next)
        });
    }
    undef(c)
}
fn sweep(s: L<'_>) -> Result<L<'_>> {
    let base = call(
        host(s)?.get(c"path")?,
        c"join",
        &[s.get(c"accounts")?.get(c"root")?, text(s, "claude")?],
    )?;
    let c = fields(s, &[("state", s), ("base", base), ("index", num(s, 0.)?)])?;
    let names = async_result(s, || call(host(s)?.get(c"fs")?, c"readdir", &[base]))?;
    let names = recover(names, s, |s, _| array(s))?;
    then(names, c, |c, a| {
        c.set(c"names", a[0])?;
        sweep_next(c, &mut [])
    })
}
fn all_next<'a>(c: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = c.get(c"state")?;
    while let Some(account) = c.get(c"iterator")?.iterator_step(c.get(c"next")?)? {
        if !account.get(c"loggedIn")?.truthy()? {
            continue;
        }
        c.set(c"account", account)?;
        let job = async_result(c, || {
            check_account(s, &mut [account.get(c"id")?, c.get(c"reason")?])
        })?;
        let job = then(job, c, |c, a| {
            let row = fields(c, &[("accountId", c.get(c"account")?.get(c"id")?)])?;
            row.spread_from(a[0])?;
            call(c.get(c"results")?, c"push", &[row])?;
            undef(c)
        })?;
        let job = recover(job, c, |c, a| {
            log(
                c.get(c"state")?,
                c"warn",
                "claude_account_cli_refresh_check_failed",
                fields(
                    c,
                    &[
                        ("accountId", c.get(c"account")?.get(c"id")?),
                        ("error", a[0].get(c"message")?),
                    ],
                )?,
            )?;
            undef(c)
        })?;
        return then(job, c, all_next);
    }
    for name in [c"refreshers", c"lastSlotAt"] {
        let map = s.get(name)?;
        let keys = call(
            s.global()?.get(c"Array")?,
            c"from",
            &[call(map, c"keys", &[])?],
        )?;
        keys.for_each(|id| {
            let found = call(
                c.get(c"list")?,
                c"some",
                &[function(id, "matches", 1, 1, |id, a| {
                    flag(id, a[0].get(c"id")?.equals(id)?)
                })?],
            )?;
            if !found.truthy()? {
                call(map, c"delete", &[id])?;
            }
            Ok(())
        })?;
    }
    let swept = async_result(s, || sweep(s))?;
    let swept = recover(swept, s, |s, _| undef(s))?;
    then(swept, c.get(c"results")?, constant)
}
fn check_all<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(s, || {
        if !s.get(c"isEnabled")?.call_plain(&[])?.truthy()? {
            return array(s);
        }
        let Some(list) = s.catch(|| call(s.get(c"accounts")?, c"listClaudeAccounts", &[]))? else {
            return array(s);
        };
        let (iterator, next) = list.iterator()?;
        let c = fields(
            s,
            &[
                ("state", s),
                ("list", list),
                ("iterator", iterator),
                ("next", next),
                ("results", array(s)?),
                ("reason", with_default(a[0], text(s, "periodic")?)?),
            ],
        )?;
        all_next(c, &mut [])
    })
}
fn status<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let refresher = call(s.get(c"refreshers")?, c"get", &[a[0]])?;
    if !refresher.truthy()? {
        return null(s);
    }
    let out = spread(call(refresher, c"status", &[])?)?;
    out.set(
        c"lastCheckAt",
        fallback(call(s.get(c"lastSlotAt")?, c"get", &[a[0]])?, V::Null)?,
    )?;
    Ok(out)
}
fn tick<'a>(s: L<'a>, reason: &str) -> Result<L<'a>> {
    recover(check_all(s, &mut [text(s, reason)?])?, s, |s, a| {
        log(
            s,
            c"warn",
            "claude_account_cli_refresh_failed",
            fields(s, &[("error", a[0].get(c"message")?)])?,
        )?;
        undef(s)
    })
}
fn start<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if s.get(c"timer")?.truthy()? {
        return undef(s);
    }
    let step = call(
        s.global()?.get(c"Math")?,
        c"round",
        &[num(s, s.get(c"intervalMs")?.number()? / 8.)?],
    )?
    .number()?
    .max(5000.);
    let delay = jitter(
        s,
        &mut [
            num(s, step)?,
            s.get(c"jitterRatio")?,
            s.get(c"random")?.call_plain(&[])?,
        ],
    )?;
    let callback = function(s, "tick", 0, 0, |s, _| tick(s, "periodic"))?;
    let timer = call(s.global()?, c"setInterval", &[callback, delay])?;
    s.set(c"timer", timer)?;
    if timer.get(c"unref")?.truthy()? {
        call(timer, c"unref", &[])?;
    }
    let boot = call(
        s.global()?,
        c"setTimeout",
        &[
            function(s, "boot", 0, 0, |s, _| tick(s, "boot"))?,
            num(s, 10000.)?,
        ],
    )?;
    if !boot.get(c"unref")?.nullish()? {
        call(boot, c"unref", &[])?;
    }
    undef(s)
}
fn stop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if s.get(c"timer")?.truthy()? {
        call(s.global()?, c"clearInterval", &[s.get(c"timer")?])?;
    }
    s.set(c"timer", null(s)?)?;
    undef(s)
}
fn create<'a>(h: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let o = default_object(a[0])?;
    let accounts = o.get(c"accounts")?;
    if !accounts.truthy()? {
        return Err(h.type_error("[claude-accounts-refresh] accounts store is required"));
    }
    let s = fields(h, &[("host", h), ("options", o), ("accounts", accounts)])?;
    for (key, default) in [(c"bufferMs", 360000.), (c"intervalMs", 120000.)] {
        let n = o.get(key)?.explicit_number()?;
        s.set(key, num(s, if n > 0. { n } else { default })?)?;
    }
    for (key, default) in [
        (
            c"minCheckGapMs",
            s.get(c"intervalMs")?.number()?.max(90000.),
        ),
        (c"jitterRatio", 0.15),
    ] {
        let n = o.get(key)?.explicit_number()?;
        s.set(key, num(s, if n >= 0. { n } else { default })?)?;
    }
    for key in [c"now", c"random", c"run"] {
        let v = o.get(key)?;
        s.set(key, if callable(v)? { v } else { h.get(key)? })?;
    }
    let enabled = o.get(c"isEnabled")?;
    s.set(
        c"isEnabled",
        if callable(enabled)? {
            enabled
        } else {
            function(h, "isEnabled", 0, 0, |h, _| {
                let env = h.get(c"process")?.get(c"env")?;
                flag(
                    h,
                    !env.get(c"CLAUDE_ACCOUNT_CLI_REFRESH")?.is_string("0")?
                        && !env.get(c"CLAUDE_OAUTH_AUTO_REFRESH")?.is_string("0")?,
                )
            })?
        },
    )?;
    let logger = o.get(c"logger")?;
    s.set(
        c"logger",
        if logger.truthy()? {
            logger
        } else {
            methods(
                h,
                &[
                    ("info", 0, |s, _| undef(s)),
                    ("warn", 0, |s, _| undef(s)),
                    ("error", 0, |s, _| undef(s)),
                ],
            )?
        },
    )?;
    let platform = o.get(c"platform")?;
    s.set(
        c"platform",
        if platform.truthy()? {
            platform
        } else {
            h.get(c"process")?.get(c"platform")?
        },
    )?;
    let account = o.get(c"user")?;
    s.set(
        c"user",
        if account.truthy()? {
            account
        } else {
            user(h, &mut [undef(h)?])?
        },
    )?;
    s.set(c"makeRefresher", o.get(c"makeRefresher")?)?;
    for key in [c"refreshers", c"lastSlotAt", c"locks"] {
        s.set(key, s.global()?.get(c"Map")?.construct(&[])?)?;
    }
    defaulted_methods(
        s,
        &[
            ("checkAll", 0, 1, check_all),
            ("checkAccount", 1, 2, check_account),
            ("exclusive", 2, 2, exclusive),
            ("status", 1, 1, status),
            ("start", 0, 0, start),
            ("stop", 0, 0, stop),
        ],
    )?
    .freeze()
}

#[napi]
pub fn claude_account_refresh_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let h = L::new(&env, ports);
    let scopes = strings(
        h,
        &[
            "user:profile",
            "user:inference",
            "user:sessions:claude_code",
            "user:mcp_servers",
            "user:file_upload",
        ],
    )?
    .freeze()?;
    h.set(c"scopes", scopes)?;
    let api = defaulted_methods(
        h,
        &[
            ("createClaudeAccountRefreshSupervisor", 0, 1, create),
            ("createCliCredentialSlot", 1, 1, create_slot),
            ("keychainServiceFor", 1, 1, service),
            ("keychainAccount", 0, 1, user),
            ("accountPhaseMs", 2, 2, phase),
            ("jitteredIntervalMs", 1, 3, jitter),
        ],
    )?;
    api.set(c"DEFAULT_SCOPES", scopes)?;
    api.set(c"DEFAULT_MIN_CHECK_GAP_MS", num(h, 90000.)?)?;
    api.set(c"DEFAULT_JITTER_RATIO", num(h, 0.15)?)?;
    Ok(api.raw())
}
