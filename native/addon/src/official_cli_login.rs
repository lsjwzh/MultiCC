//! Keep the account reminder read-only. The host supplies the existing profile
//! transport, account store and event loop. Each detector owns one cached profile.
use crate::host_api::*;
use multicc_core::cli_login_identity::{codex_identity, profile_cache_key};
use napi_derive::napi;

fn default_file<'a>(host: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let env = if args[0].undefined()? {
        host.get(c"process")?.get(c"env")?
    } else {
        args[0]
    };
    let path = host.get(c"path")?;
    let dir = env.get(c"CODEX_HOME")?;
    let home = if dir.truthy()? {
        call(path, c"resolve", &[dir])?
    } else {
        call(
            path,
            c"join",
            &[
                host.get(c"homedir")?.call_plain(&[])?,
                text(host, ".codex")?,
            ],
        )?
    };
    call(path, c"join", &[home, text(host, "auth.json")?])
}

fn read_codex<'a>(host: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let file = args[0];
    let contents = if file.kind()? == sys::ValueType::napi_string {
        std::fs::read(file.coerce_string()?.to_string_lossy()).ok()
    } else {
        // Buffer paths, file URLs and descriptors obey Node's filesystem rules.
        host.catch(|| host.get(c"readFile")?.call_plain(&[file]))?
            .map(|v| v.coerce_string().map(|s| s.utf8_lossy_bytes()))
            .transpose()?
    };
    let value = contents
        .as_deref()
        .and_then(|b| codex_identity(&String::from_utf8_lossy(b)));
    host.from_value(&value.unwrap_or(V::Null))
}

fn logged_out(s: L<'_>) -> Result<L<'_>> {
    fields(s, &[("loggedIn", flag(s, false)?)])
}

fn same_text(a: L<'_>, b: L<'_>) -> Result<bool> {
    if !a.truthy()? || !b.truthy()? {
        return Ok(false);
    }
    fn normalized(v: L<'_>) -> Result<L<'_>> {
        call(call(string(v)?, c"trim", &[])?, c"toLowerCase", &[])
    }
    normalized(a)?.equals(normalized(b)?)
}

fn own(row: L<'_>) -> Result<bool> {
    Ok(row.get(c"loggedIn")?.truthy()? && !row.get(c"cliCopy")?.truthy()?)
}

fn status<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let accounts = s.get(c"accounts")?;
    let (cli, in_store) = if args[0].is_string("codex")? {
        let cli = read_codex(s.get(c"host")?, &mut [s.get(c"file")?])?;
        if !cli.truthy()? {
            return logged_out(s);
        }
        let matches = function(cli, "matches", 1, 1, |cli, a| {
            let row = a[0];
            let same = own(row)?
                && same_text(row.get(c"accountExternalId")?, cli.get(c"accountId")?)?
                && (!cli.get(c"email")?.truthy()?
                    || !row.get(c"email")?.truthy()?
                    || same_text(row.get(c"email")?, cli.get(c"email")?)?);
            flag(cli, same)
        })?;
        (
            cli,
            call(
                call(accounts, c"listCodexAccounts", &[])?,
                c"some",
                &[matches],
            )?,
        )
    } else {
        let cli = s.get(c"claude")?;
        if !cli.truthy()? {
            return logged_out(s);
        }
        let rows = call(accounts, c"listClaudeAccounts", &[])?;
        let rows = call(
            rows,
            c"filter",
            &[function(s, "own", 1, 1, |s, a| flag(s, own(a[0])?))?],
        )?;
        let matches = function(s, "matches", 1, 1, |s, a| {
            let cli = s.get(c"claude")?;
            let row = a[0];
            let data = call(
                s.get(c"accounts")?,
                c"readClaudeCredential",
                &[row.get(c"id")?],
            )?;
            let matched = if same_text(data.optional(c"account_uuid")?, cli.get(c"accountUuid")?)? {
                true
            } else {
                let email = data.optional(c"email")?;
                same_text(
                    if email.truthy()? {
                        email
                    } else {
                        row.get(c"email")?
                    },
                    cli.get(c"email")?,
                )?
            };
            flag(s, matched)
        })?;
        let found = call(rows, c"some", &[matches])?.truthy()?
            || (!cli.get(c"email")?.truthy()?
                && !cli.get(c"accountUuid")?.truthy()?
                && rows.get(c"length")?.number()? > 0.);
        (cli, flag(s, found)?)
    };
    fields(
        s,
        &[
            ("loggedIn", flag(s, true)?),
            ("email", cli.get(c"email")?),
            ("inStore", in_store),
        ],
    )
}

fn record_profile<'a>(ctx: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let s = ctx.get(c"state")?;
    let profile = args[0];
    let email = fallback(profile.optional(c"email")?, "".into())?;
    let uuid = fallback(profile.optional(c"account_uuid")?, "".into())?;
    if email.truthy()? || uuid.truthy()? {
        s.set(c"profile", profile)?;
        s.set(c"key", ctx.get(c"key")?)?;
    }
    s.set(
        c"claude",
        fields(s, &[("email", email), ("accountUuid", uuid)])?,
    )?;
    undef(s)
}

fn inspect_cli<'a>(s: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let cli = args[0];
    if !cli.truthy()? || !cli.get(c"ok")?.truthy()? || !cli.get(c"accessToken")?.truthy()? {
        s.set(c"claude", null(s)?)?;
        return undef(s);
    }
    let token = cli.get(c"accessToken")?;
    let key = text(s, &profile_cache_key(&string(token)?.coerce_string()?))?;
    let ctx = fields(s, &[("state", s), ("key", key)])?;
    if key.equals(s.get(c"key")?)? {
        return record_profile(ctx, &mut [s.get(c"profile")?]);
    }
    let job = async_result(s, || {
        s.get(c"fetchProfile")?
            .call_plain(&[s.get(c"fetch")?, token])
    })?;
    let job = recover(job, s, |s, _| undef(s))?;
    then(job, ctx, record_profile)
}

fn detect<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let running = s.get(c"running")?;
    if running.truthy()? {
        return Ok(running);
    }
    let job = async_result(s, || s.get(c"readClaude")?.call_plain(&[]))?;
    let job = recover(job, s, |s, _| undef(s))?;
    let job = then(job, s, inspect_cli)?;
    let job = recover(job, s, |s, _| undef(s))?;
    let clear = function(s, "clearRunning", 0, 0, |s, _| {
        s.set(c"running", null(s)?)?;
        undef(s)
    })?;
    let job = call(job, c"finally", &[clear])?;
    s.set(c"running", job)?;
    Ok(job)
}

fn start<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    if !s.get(c"timer")?.truthy()? {
        let tick = s.get(c"tick")?;
        let timer = call(s.global()?, c"setInterval", &[tick, s.get(c"interval")?])?;
        s.set(c"timer", timer)?;
        if timer.get(c"unref")?.truthy()? {
            call(timer, c"unref", &[])?;
        }
        let initial = call(s.global()?, c"setTimeout", &[tick, num(s, 5000.)?])?;
        if !initial.get(c"unref")?.nullish()? {
            call(initial, c"unref", &[])?;
        }
    }
    undef(s)
}

fn stop<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let timer = s.get(c"timer")?;
    if timer.truthy()? {
        call(s.global()?, c"clearInterval", &[timer])?;
    }
    s.set(c"timer", null(s)?)?;
    undef(s)
}

fn create<'a>(host: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(args[0])?;
    let accounts = opts.get(c"accounts")?;
    let fetch = with_default(opts.get(c"fetchImpl")?, host.get(c"fetch")?)?;
    let read = with_default(opts.get(c"readClaudeCli")?, host.get(c"readClaude")?)?;
    let mut profile = opts.get(c"fetchProfile")?;
    if profile.undefined()? {
        profile = host.get(c"fetchProfile")?;
    }
    let mut file = opts.get(c"codexAuthFile")?;
    if file.undefined()? {
        file = default_file(host, &mut [undef(host)?])?;
    }
    let interval = with_default(opts.get(c"intervalMs")?, num(host, 120000.)?)?;
    if !accounts.truthy()? {
        return Err(host.type_error("[official-accounts-cli-login] accounts store is required"));
    }
    let s = fields(
        host,
        &[
            ("host", host),
            ("accounts", accounts),
            ("fetch", fetch),
            ("readClaude", read),
            ("fetchProfile", profile),
            ("file", file),
            ("interval", interval),
        ],
    )?;
    let api = methods(
        s,
        &[
            ("detect", 0, detect),
            ("status", 1, status),
            ("start", 0, start),
            ("stop", 0, stop),
        ],
    )?;
    s.set(c"tick", api.get(c"detect")?)?;
    api.freeze()
}

#[napi]
pub fn official_cli_login_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(defaulted_methods(
        L::new(&env, ports),
        &[
            ("createCliLoginDetector", 0, 1, create),
            ("defaultCodexAuthFile", 0, 1, default_file),
            ("readCodexCliLogin", 1, 1, read_codex),
        ],
    )?
    .raw())
}
