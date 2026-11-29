use super::*;
pub(super) fn snapshot(v: L<'_>) -> Result<L<'_>> {
    if v.truthy()? && object(v)? {
        spread(v)
    } else {
        null(v)
    }
}
pub(super) fn follow<'a>(p: L<'a>, target: L<'a>, before: L<'a>) -> Result<L<'a>> {
    let o = opts(p)?;
    let before = if before.undefined()? {
        snapshot(target.get(c"subagent")?)?
    } else {
        before
    };
    let input = pick(
        target,
        &[c"cli", c"provider", c"subagent", c"ephemeral", c"loginFlow"],
    )?;
    input.set(
        c"bindings",
        flag(
            p,
            callable(o.get(c"validProviderId")?)? && callable(o.get(c"getProviders")?)?,
        )?,
    )?;
    let mut candidate = core("subagentCandidate", input)?;
    if eq(candidate.get(c"action")?, "keep")? {
        return null(p);
    }
    let mut providers = undef(p)?;
    if eq(candidate.get(c"action")?, "defaults")? {
        let defaults = or(call(o, c"getProviderDefaults", &[])?, obj(p)?)?;
        providers = call(o, c"getProviders", &[])?;
        input.set(c"providerDefaults", defaults)?;
        candidate = core("subagentCandidate", input)?;
    }
    let mut next = candidate.get(c"value")?;
    if eq(candidate.get(c"action")?, "validate")? {
        let checked = call(
            o,
            c"validProviderId",
            &[candidate.get(c"family")?, candidate.get(c"providerId")?],
        )?;
        let facts = fields(p, &[("candidate", candidate), ("checked", checked)])?;
        let mut result = core("subagentResult", facts)?;
        if eq(result.get(c"action")?, "proxy")? {
            facts.set(
                c"proxyable",
                call(
                    providers,
                    c"codexProviderProxyable",
                    &[checked.get(c"value")?],
                )?,
            )?;
            result = core("subagentResult", facts)?;
        }
        next = result.get(c"value")?;
    }
    target.assign(c"subagent", next)?;
    let cli = target.get(c"cli")?;
    let states = target.get(c"cliStates")?;
    if !states.nullish()? {
        let lane = states.get_key(cli)?;
        if lane.truthy()? {
            lane.assign(c"subagent", snapshot(next)?)?
        }
    }
    let after = snapshot(next)?;
    if (!before.truthy()? && !after.truthy()?)
        || (before.truthy()?
            && after.truthy()?
            && before
                .get(c"providerId")?
                .equals(after.get(c"providerId")?)?
            && before.get(c"model")?.equals(after.get(c"model")?)?)
    {
        return null(p);
    }
    let family = text(
        p,
        if eq(cli, "codex")? || eq(cli, "codex-exp")? {
            "codex"
        } else {
            "claude"
        },
    )?;
    let describe = |route: L<'a>| -> Result<L<'a>> {
        if !route.truthy()? {
            return null(p);
        }
        let name = if callable(providers.optional(c"getProvider")?)? {
            p.catch(|| {
                let entry = call(
                    providers,
                    c"getProvider",
                    &[family, route.get(c"providerId")?],
                )?;
                or(
                    entry.optional(c"name")?,
                    or(entry.optional(c"label")?, null(p)?)?,
                )
            })?
            .unwrap_or(null(p)?)
        } else {
            null(p)?
        };
        fields(
            p,
            &[
                ("providerId", route.get(c"providerId")?),
                ("model", route.get(c"model")?),
                ("name", name),
            ],
        )
    };
    fields(
        p,
        &[
            ("family", family),
            ("from", describe(before)?),
            ("to", describe(after)?),
        ],
    )
}
