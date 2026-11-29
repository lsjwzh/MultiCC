//! Negotiate the version and capabilities before constructing a CPR adapter.
use super::*;
pub(super) const CAPABILITIES: &[&str] = &[
    "providerStore",
    "spawnEnvironment",
    "protocolProxy",
    "agentRouting",
    "normalizedUsage",
];
const METHODS: &[&str] = &[
    "resolveSpawnEnv",
    "buildChildEnv",
    "resolveSessionWireModel",
    "normalizeUsageEvent",
    "mountClaudeProxy",
    "mountCodexProxy",
];
pub(super) fn required(p: L<'_>) -> Result<L<'_>> {
    let out = obj(p)?;
    for name in CAPABILITIES {
        out.set_key(text(p, name)?, num(p, 1.)?)?;
    }
    freeze(out)
}
pub(super) fn fail<'a>(p: L<'a>, message: &str, code: &str) -> Result<L<'a>> {
    let error = root(p)?
        .get(c"PortError")?
        .construct(&[text(p, message)?, text(p, code)?])?;
    Err(error.throw_error())
}
fn major<'a>(p: L<'a>, value: L<'a>, label: &str) -> Result<(L<'a>, f64)> {
    let value = call(string(coalesce(value, text(p, "")?)?)?, c"trim", &[])?;
    let parts = call(
        regex(p, r"^(\d+)\.(\d+)(?:\.(\d+))?(?:[-+].*)?$", "")?,
        c"exec",
        &[value],
    )?;
    if !parts.truthy()? {
        return Err(root(p)?
            .get(c"PortError")?
            .construct(&[
                text(p, &format!("{label} must be an explicit semver"))?,
                text(p, "CPR_API_VERSION_MISSING")?,
            ])?
            .throw_error());
    }
    Ok((value, parts.element(1)?.number()?))
}
pub(super) fn validate<'a>(p: L<'a>, router: L<'a>) -> Result<L<'a>> {
    if !object(router)? {
        return fail(p, "CPR router is required", "CPR_ROUTER_MISSING");
    }
    let (version, v) = major(p, router.get(c"API_VERSION")?, "CPR API_VERSION")?;
    if v == 0. {
        return fail(
            p,
            &format!(
                "CPR API {} is compatibility-only and may run only in legacy mode",
                s(version)?
            ),
            "CPR_LEGACY_ONLY",
        );
    }
    if v != 1. {
        return fail(
            p,
            &format!("CPR API major {v} is incompatible with ProviderRouterPort major 1"),
            "CPR_API_MAJOR_MISMATCH",
        );
    }
    let caps = router.get(c"CAPABILITIES")?;
    if !object(caps)? || caps.is_array()? {
        return fail(
            p,
            "CPR CAPABILITIES are required",
            "CPR_CAPABILITIES_MISSING",
        );
    }
    let negotiated = obj(p)?;
    for name in CAPABILITIES {
        let key = text(p, name)?;
        if !own(caps, key)? {
            return fail(
                p,
                &format!("CPR capability is required: {name}"),
                "CPR_CAPABILITY_MISSING",
            );
        }
        let cap = caps.get_key(key)?;
        let (_, v) = major(p, cap, &format!("CPR capability {name}"))?;
        if v != 1. {
            return fail(
                p,
                &format!("CPR capability {name} major {v} is incompatible with 1"),
                "CPR_CAPABILITY_INCOMPATIBLE",
            );
        }
        negotiated.set_key(key, cap)?;
    }
    for name in METHODS {
        if !callable(router.get_key(text(p, name)?)?)? {
            return fail(
                p,
                &format!("CPR method is required: {name}"),
                "CPR_METHOD_MISSING",
            );
        }
    }
    freeze(fields(
        p,
        &[
            ("apiVersion", version),
            ("capabilities", freeze(negotiated)?),
        ],
    )?)
}
pub(super) fn embedding<'a>(p: L<'a>, value: L<'a>) -> Result<L<'a>> {
    if !object(value)? || value.is_array()? {
        return fail(
            p,
            "embeddingPaths must be explicitly injected",
            "CPR_PATHS_REQUIRED",
        );
    }
    let cpr = value.get(c"cprPaths")?;
    let homes = call(
        string(or(value.get(c"codexHomesDir")?, text(p, "")?)?)?,
        c"trim",
        &[],
    )?;
    if !object(cpr)? || cpr.is_array()? {
        return fail(
            p,
            "embeddingPaths.cprPaths is required",
            "CPR_PATHS_REQUIRED",
        );
    }
    let path = root(p)?.get(c"path")?;
    let absolute = |v| call(path, c"isAbsolute", &[v])?.truthy();
    if !absolute(string(or(cpr.get(c"home")?, text(p, "")?)?)?)? {
        return fail(
            p,
            "embeddingPaths.cprPaths.home must be absolute",
            "CPR_PATHS_INVALID",
        );
    }
    let all = entries(cpr)?;
    for i in 0..length(all)? {
        let pair = all.element(i)?;
        let candidate = pair.element(1)?;
        if candidate.kind()? == sys::ValueType::napi_string
            && candidate.truthy()?
            && !absolute(candidate)?
        {
            return fail(
                p,
                &format!(
                    "embeddingPaths.cprPaths.{} must be absolute",
                    s(pair.element(0)?)?
                ),
                "CPR_PATHS_INVALID",
            );
        }
    }
    if !absolute(homes)? {
        return fail(
            p,
            "embeddingPaths.codexHomesDir must be absolute",
            "CPR_PATHS_INVALID",
        );
    }
    freeze(fields(
        p,
        &[
            ("cprPaths", freeze(spread(cpr)?)?),
            ("codexHomesDir", homes),
        ],
    )?)
}
