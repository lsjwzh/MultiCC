use super::*;
fn source(v: L<'_>) -> Result<L<'_>> {
    let old = v.get(c"oauthSource")?;
    if old.truthy()? {
        return Ok(old);
    }
    let accounts = call(
        ports(v)?.get(c"officialAccounts")?,
        c"createOfficialAccountStore",
        &[],
    )?;
    let credentials = call(
        ports(v)?.get(c"accountCredentials")?,
        c"createClaudeAccountCredentialService",
        &[fields(v, &[("accounts", accounts)])?],
    )?;
    let source = fields(
        v,
        &[
            ("accounts", accounts),
            ("credentials", credentials),
            ("fetch", ports(v)?.get(c"outboundFetch")?),
        ],
    )?;
    v.set(c"oauthSource", source)?;
    Ok(source)
}
fn oauth_next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let index = p.get(c"index")?.number()? as u32;
    let rows = p.get(c"accounts")?;
    if index >= length(rows)? {
        return null(p);
    }
    let account = rows.element(index)?;
    p.set(c"index", num(p, index as f64 + 1.)?)?;
    p.set(c"account", account)?;
    let job = async_result(p, || {
        call(
            p.get(c"source")?.get(c"credentials")?,
            c"peekAccountToken",
            &[account.get(c"id")?],
        )
    })?;
    let job = then(job, p, |p, a| {
        let cred = a[0];
        if !cred.truthy()? || !cred.get(c"token")?.truthy()? {
            return null(p);
        }
        let f = or(
            p.get(c"source")?.get(c"fetch")?,
            ports(p)?.get(c"outboundFetch")?,
        )?;
        then(
            call(
                ports(p)?.get(c"claudeOAuth")?,
                c"fetchUsage",
                &[f, cred.get(c"token")?],
            )?,
            p,
            |p, a| {
                let summary = parse::oauth(a[0])?;
                if !summary.truthy()? {
                    return null(p);
                }
                let a_ = p.get(c"account")?;
                fields(
                    p,
                    &[
                        ("status", text(p, "ok")?),
                        ("fetchedAt", date_now(p)?),
                        ("source", text(p, "oauth")?),
                        ("url", ports(p)?.get(c"claudeOAuth")?.get(c"USAGE_URL")?),
                        (
                            "account",
                            fields(
                                p,
                                &[
                                    ("id", a_.get(c"id")?),
                                    ("label", or(a_.get(c"label")?, text(p, "")?)?),
                                    ("email", or(a_.get(c"email")?, text(p, "")?)?),
                                ],
                            )?,
                        ),
                        ("summary", summary),
                        ("usage", a[0]),
                    ],
                )
            },
        )
    })?;
    then(recover(job, p, |p, _| null(p))?, p, |p, a| {
        if a[0].truthy()? {
            Ok(a[0])
        } else {
            oauth_next(p, &mut [])
        }
    })
}
fn oauth<'a>(v: L<'a>, prefer: L<'a>) -> Result<L<'a>> {
    let source = match v.catch(|| source(v))? {
        Some(v) => v,
        None => return resolved(null(v)?),
    };
    let accounts = match v.catch(|| call(source.get(c"accounts")?, c"listClaudeAccounts", &[]))? {
        Some(v) => v,
        None => return resolved(null(v)?),
    };
    let ordered = array(v)?;
    if prefer.truthy()? {
        for matches in [true, false] {
            accounts.for_each(|a| {
                let matching = a.truthy()? && a.get(c"id")?.equals(prefer)?;
                if matching == matches {
                    push(ordered, a)?
                }
                Ok(())
            })?;
        }
    } else {
        accounts.for_each(|a| push(ordered, a))?;
    }
    let p = ctx(
        v,
        &[
            ("source", source),
            ("accounts", ordered),
            ("index", num(v, 0.)?),
        ],
    )?;
    oauth_next(p, &mut [])
}
fn cli(v: L<'_>) -> Result<L<'_>> {
    let f = with_default(
        v.get(c"cliSource")?,
        ports(v)?.get(c"cliUsage")?.get(c"fetchCliUsage")?,
    )?;
    let job = recover(async_result(v, || f.call_plain(&[]))?, v, |p, _| null(p))?;
    then(job, v, |p, a| {
        let read = a[0];
        if !read.truthy()? || !read.get(c"usage")?.truthy()? {
            return null(p);
        }
        let summary = parse::oauth(read.get(c"usage")?)?;
        if !summary.truthy()? {
            return null(p);
        }
        let a = read.get(c"account")?;
        let account = fields(
            p,
            &[
                ("id", or(a.optional(c"id")?, text(p, "cli")?)?),
                (
                    "label",
                    or(a.optional(c"label")?, text(p, "Claude Code CLI")?)?,
                ),
                ("email", or(a.optional(c"email")?, text(p, "")?)?),
                (
                    "subscriptionType",
                    or(a.optional(c"subscriptionType")?, text(p, "")?)?,
                ),
                ("store", or(a.optional(c"store")?, text(p, "")?)?),
            ],
        )?;
        fields(
            p,
            &[
                ("status", text(p, "ok")?),
                ("fetchedAt", date_now(p)?),
                ("source", text(p, "cli-oauth")?),
                ("url", ports(p)?.get(c"claudeOAuth")?.get(c"USAGE_URL")?),
                ("account", account),
                ("summary", summary),
                ("usage", read.get(c"usage")?),
            ],
        )
    })
}
fn usage<'a>(p: L<'a>, options: L<'a>) -> Result<L<'a>> {
    let options = default_object(options)?;
    then(
        oauth(p, with_default(options.get(c"accountId")?, text(p, "")?)?)?,
        p,
        |p, a| {
            if a[0].truthy()? {
                return Ok(a[0]);
            }
            then(cli(p)?, p, |p, a| {
                if a[0].truthy()? {
                    Ok(a[0])
                } else {
                    browser_sources(p)
                }
            })
        },
    )
}
pub(super) fn api(p: L<'_>) -> Result<L<'_>> {
    let api = defaulted_methods(
        p,
        &[
            ("fetchClaudeUsage", 0, 1, |p, a| {
                async_result(p, || usage(p, a[0]))
            }),
            ("fetchClaudeUsageViaOAuth", 0, 1, |p, a| {
                async_result(p, || oauth(p, with_default(a[0], text(p, "")?)?))
            }),
            ("fetchClaudeUsageViaCli", 0, 0, |p, _| {
                async_result(p, || cli(p))
            }),
            ("summarizeOAuthUsage", 1, 1, |_, a| parse::oauth(a[0])),
            ("configureClaudeOAuthSource", 1, 1, |p, a| {
                p.set(c"oauthSource", a[0])?;
                undef(p)
            }),
            ("configureClaudeCliUsageSource", 1, 1, |p, a| {
                p.set(
                    c"cliSource",
                    callable_default(a[0], ports(p)?.get(c"cliUsage")?.get(c"fetchCliUsage")?)?,
                )?;
                undef(p)
            }),
            ("readClaudeUsageApi", 1, 1, |p, a| {
                async_result(p, || pages::claude_api(p, a[0]))
            }),
            ("summarizeUsageText", 1, 2, |p, a| {
                parse::summary(a[0], with_default(a[1], date_now(p)?)?, "claude")
            }),
            ("usagePanelReady", 1, 1, |_, a| parse::ready(a[0], "claude")),
            ("windowTokenForLabel", 1, 1, |_, a| {
                parse::window(a[0], true)
            }),
            ("parseClaudeReset", 1, 2, |p, a| {
                parse::reset(a[0], with_default(a[1], date_now(p)?)?, true)
            }),
            ("readClaudeUsageFromPage", 1, 1, |p, a| {
                async_result(p, || pages::read(p, a[0]))
            }),
        ],
    )?;
    api.set(c"CLAUDE_USAGE_URL", p.get(c"url")?)?;
    Ok(api)
}
