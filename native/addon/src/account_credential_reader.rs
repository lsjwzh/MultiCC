//! Credential reads join the supervisor's account lock. Delegation happens
//! after releasing that lock and all readers of the same account share a Promise.
use crate::event_push_ports::util::*;
use napi_derive::napi;
const REFRESH: f64 = 300_000.;
const PEEK: f64 = 60_000.;
fn options(p: L<'_>) -> Result<L<'_>> {
    p.get(c"options")
}
fn clock(p: L<'_>) -> Result<L<'_>> {
    let f = options(p)?.get(c"now")?;
    if f.truthy()? {
        f.call_plain(&[])
    } else {
        date_now(p)
    }
}
fn read<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    call(
        options(p)?.get(c"accounts")?,
        c"readClaudeCredential",
        &[id],
    )
}
fn stored<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let data = read(p, id)?;
    call(
        root(p)?,
        c"credential",
        &[fields(
            p,
            &[("operation", text(p, "stored")?), ("data", data)],
        )?],
    )
}
fn usable<'a>(p: L<'a>, v: L<'a>, margin: f64) -> Result<L<'a>> {
    call(
        root(p)?,
        c"credential",
        &[fields(
            p,
            &[
                ("operation", text(p, "usable")?),
                ("stored", v),
                ("margin", num(p, margin)?),
                ("now", clock(p)?),
            ],
        )?],
    )
}
fn fresh<'a>(p: L<'a>, v: L<'a>, margin: f64) -> Result<bool> {
    let expiry = v.get(c"expiresAt")?;
    Ok(expiry.nullish()? || expiry.number()? > clock(p)?.number()? + margin)
}
fn token(v: L<'_>) -> Result<L<'_>> {
    fields(v, &[("token", v)])
}
fn missing(reason: L<'_>) -> Result<L<'_>> {
    fields(reason, &[("token", null(reason)?), ("reason", reason)])
}
fn locked<'a>(ctx: L<'a>, run: Action) -> Result<L<'a>> {
    let p = ctx.get(c"reader")?;
    let id = ctx.get(c"id")?;
    let lock = options(p)?.get(c"exclusive")?;
    let reader = function(ctx, "readLocked", 0, 0, run)?;
    async_result(ctx, || {
        if callable(lock)? {
            lock.call_plain(&[id, reader])
        } else {
            reader.call_plain(&[])
        }
    })
}
fn read_locked<'a>(ctx: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    stored(ctx.get(c"reader")?, ctx.get(c"id")?)
}
fn read_account<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let inflight = p.get(c"inflight")?;
    let pending = get(inflight, id)?;
    if pending.truthy()? {
        return Ok(pending);
    }
    let ctx = fields(p, &[("reader", p), ("id", id)])?;
    let job = then(locked(ctx, read_locked)?, ctx, initial)?;
    let job = call(
        job,
        c"finally",
        &[function(ctx, "finishRead", 0, 0, |ctx, _| {
            delete(ctx.get(c"reader")?.get(c"inflight")?, ctx.get(c"id")?)?;
            undef(ctx)
        })?],
    )?;
    put(inflight, id, job)?;
    Ok(job)
}
fn initial<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let p = ctx.get(c"reader")?;
    let before = a[0];
    let copy = before.get(c"ok")?.truthy()? && before.get(c"cliCopy")?.truthy()?;
    let direct = usable(p, before, if copy { PEEK } else { REFRESH })?;
    let refresh = options(p)?.get(c"onNeedsRefresh")?;
    if direct.get(c"token")?.truthy()?
        || !before.get(c"ok")?.truthy()?
        || copy
        || !callable(refresh)?
    {
        return Ok(direct);
    }
    ctx.set(c"before", before)?;
    let delegated = async_result(p, || {
        call(
            root(p)?,
            c"withTimeout",
            &[refresh.call_plain(&[ctx.get(c"id")?])?, p.get(c"timeout")?],
        )
    })?;
    let outcome = recover(delegated, ctx, |ctx, a| {
        let logger = options(ctx.get(c"reader")?)?.get(c"logger")?;
        if logger.truthy()? {
            call(
                logger,
                c"warn",
                &[
                    text(ctx, "claude_account_refresh_delegation_failed")?,
                    fields(
                        ctx,
                        &[
                            ("accountId", ctx.get(c"id")?),
                            ("error", a[0].get(c"message")?),
                        ],
                    )?,
                ],
            )?;
        }
        null(ctx)
    })?;
    then(outcome, ctx, |ctx, a| {
        ctx.set(c"outcome", a[0])?;
        then(locked(ctx, read_locked)?, ctx, after_refresh)
    })
}
fn after_refresh<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let before = ctx.get(c"before")?;
    let after = a[0];
    if after.get(c"ok")?.truthy()?
        && !after
            .get(c"accessToken")?
            .equals(before.get(c"accessToken")?)?
    {
        return token(after.get(c"accessToken")?);
    }
    if fresh(ctx.get(c"reader")?, before, PEEK)? {
        return token(before.get(c"accessToken")?);
    }
    missing(cat(
        ctx,
        &[
            text(ctx, "cli_refresh_")?,
            fallback(
                ctx.get(c"outcome")?.optional(c"outcome")?,
                "unavailable".into(),
            )?,
        ],
    )?)
}
fn recover_account<'a>(p: L<'a>, id: L<'a>, failed: L<'a>) -> Result<L<'a>> {
    async_result(p, || {
        if !failed.truthy()? {
            return missing(text(p, "failed_token_missing")?);
        }
        let ctx = fields(p, &[("reader", p), ("id", id), ("failed", failed)])?;
        locked(ctx, |ctx, _| {
            let p = ctx.get(c"reader")?;
            let record = stored(p, ctx.get(c"id")?)?;
            if !record.get(c"ok")?.truthy()? {
                return missing(record.get(c"reason")?);
            }
            if !record.get(c"accessToken")?.equals(ctx.get(c"failed")?)?
                && fresh(p, record, REFRESH)?
            {
                return token(record.get(c"accessToken")?);
            }
            missing(text(p, "credential_unchanged")?)
        })
    })
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    if !opts.get(c"accounts")?.truthy()? {
        return Err(opts.type_error("[claude-account-credentials] accounts store is required"));
    }
    let ms = opts.get(c"refreshWaitMs")?.explicit_number()?;
    let p = fields(
        ports,
        &[
            ("ports", ports),
            ("options", opts),
            ("inflight", map(ports)?),
            ("timeout", num(ports, if ms > 0. { ms } else { 8000. })?),
        ],
    )?;
    methods(
        p,
        &[
            ("readAccountToken", 1, |p, a| read_account(p, a[0])),
            ("peekAccountToken", 1, |p, a| {
                usable(p, stored(p, a[0])?, PEEK)
            }),
            ("readOfficialCredential", 1, |p, a| {
                if object(a[0])? {
                    return read_account(p, a[0].get(c"accountId")?);
                }
                let shared = options(p)?.get(c"sharedLoginReader")?;
                if callable(shared)? {
                    return shared.call_plain(&[a[0]]);
                }
                let job = invoke(
                    root(p)?,
                    c"readCli",
                    &[fields(p, &[("keychainService", a[0])])?],
                )?;
                then(job, p, |p, a| {
                    let v = a[0];
                    if v.get(c"ok")?.truthy()? && fresh(p, v, 0.)? {
                        token(v.get(c"accessToken")?)
                    } else {
                        missing(fallback(v.get(c"reason")?, "access_token_expired".into())?)
                    }
                })
            }),
            ("recoverAccountToken", 2, |p, a| {
                recover_account(p, a[0], a[1])
            }),
            ("recoverOfficialCredential", 2, |p, a| {
                if object(a[0])? {
                    recover_account(p, a[0].get(c"accountId")?, a[1])
                } else {
                    resolved(missing(text(p, "unmanaged_login")?)?)
                }
            }),
            ("status", 1, |p, a| {
                let stamp = read(p, a[0])?.optional(c"last_refresh")?;
                let date = if stamp.truthy()? {
                    call(p.global()?.get(c"Date")?, c"parse", &[stamp])?
                } else {
                    null(p)?
                };
                fields(
                    p,
                    &[
                        ("refreshCount", num(p, 0.)?),
                        ("lastError", null(p)?),
                        ("lastRefreshAt", if finite(date)? { date } else { null(p)? }),
                        ("blockedUntil", null(p)?),
                        ("renewedBy", text(p, "cli")?),
                    ],
                )
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn account_credential_reader_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = defaulted_methods(p, &[("createClaudeAccountCredentialService", 0, 1, create)])?;
    api.set(c"EXPIRY_MARGIN_MS", num(p, REFRESH)?)?;
    Ok(api.raw())
}
