use super::*;

fn exact<'a>(release: L<'a>, name: &str, url: L<'a>) -> Result<Option<L<'a>>> {
    let assets = release.get(c"assets")?;
    if !assets.is_array()? {
        return Ok(None);
    }
    let mut found = None;
    let mut count = 0;
    assets.for_each(|a| {
        if a.optional(c"name")?.is_string(name)? {
            found = Some(a);
            count += 1
        }
        Ok(())
    })?;
    let Some(asset) = found else { return Ok(None) };
    if count != 1
        || !asset.get(c"state")?.is_string("uploaded")?
        || !asset.get(c"browser_download_url")?.equals(url)?
    {
        return Ok(None);
    }
    let size = num(asset, asset.get(c"size")?.number()?)?;
    if positive(size)? {
        Ok(Some(copy(asset, &[("size", size)])?))
    } else {
        Ok(None)
    }
}
fn stamp(v: L<'_>) -> Result<bool> {
    Ok(v.kind()? == sys::ValueType::napi_string
        && finite(call(v.global()?.get(c"Date")?, c"parse", &[v])?)?)
}
pub(super) fn manifest<'a>(v: L<'a>, id: L<'a>, asset: L<'a>, signer: L<'a>) -> Result<bool> {
    if !v.truthy()? || !v.get(c"schemaVersion")?.is_number(1.)? {
        return Ok(false);
    }
    let mut release = v.get(c"releaseVersion")?;
    if release.nullish()? {
        release = v.get(c"serverVersion")?
    }
    if !v.get(c"releaseTag")?.equals(id.get(c"tag")?)? || !release.equals(id.get(c"version")?)? {
        return Ok(false);
    }
    let value = v.get(c"versionName")?;
    if value.kind()? != sys::ValueType::napi_string
        || !matches(value, "^[0-9A-Za-z][0-9A-Za-z._-]{0,79}$")?
    {
        return Ok(false);
    }
    let size = v.get(c"size")?;
    if !positive(v.get(c"versionCode")?)?
        || !safe_integer(size)?
        || !size.equals(asset.get(c"size")?)?
    {
        return Ok(false);
    }
    for (key, re) in [
        (c"sha256", HASH),
        (c"signerSha256", HASH),
        (c"gitCommit", "^[a-f0-9]{40,64}$"),
    ] {
        let val = v.get(key)?;
        if val.kind()? != sys::ValueType::napi_string || !matches(val, re)? {
            return Ok(false);
        }
    }
    Ok(v.get(c"signerSha256")?.equals(signer)? && stamp(v.get(c"builtAt")?)?)
}
fn parsed(v: L<'_>) -> Result<L<'_>> {
    Ok(v.catch(|| parse(v))?.unwrap_or(null(v)?))
}
fn fetch<'a>(ctx: L<'a>, metadata: bool) -> Result<L<'a>> {
    let state = ctx.get(c"state")?;
    let id = ctx.get(c"id")?;
    let (key, limit, accept) = if metadata {
        (c"manifestUrl", MAX_MANIFEST, "application/json")
    } else {
        (c"apiUrl", 1048576., "application/vnd.github+json")
    };
    let headers = fields(
        ctx,
        &[
            ("User-Agent", text(ctx, "multicc-apk-distribution/1.0")?),
            ("Accept", text(ctx, accept)?),
        ],
    )?;
    if !metadata {
        headers.set(c"X-GitHub-Api-Version", text(ctx, "2022-11-28")?)?;
    }
    let allowed = function(ctx, "allowHost", 1, 1, move |s, a| {
        flag(
            s,
            if metadata {
                a[0].is_string("github.com")?
                    || a[0].is_string("release-assets.githubusercontent.com")?
                    || a[0].is_string("objects.githubusercontent.com")?
            } else {
                a[0].is_string("api.github.com")?
            },
        )
    })?;
    let options = fields(
        ctx,
        &[
            ("allowHost", allowed),
            ("headers", headers),
            ("maxBytes", num(ctx, limit)?),
            ("maxRedirects", num(ctx, 3.)?),
        ],
    )?;
    state
        .get(c"requestText")?
        .call_plain(&[state.get(c"deps")?, id.get(key)?, options])
}
fn failure<'a>(ctx: L<'a>, err: L<'a>, metadata: bool) -> Result<L<'a>> {
    let missing = err.optional(c"statusCode")?.is_number(404.)?;
    let (state, reason) = match (metadata, missing) {
        (true, true) => ("missing", "manifest_missing"),
        (true, false) => ("unknown", "manifest_unavailable"),
        (false, true) => ("missing", "release_missing"),
        (false, false) => ("unknown", "release_unavailable"),
    };
    status(ctx, state, reason)
}
fn checked<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let data = parsed(a[0])?;
    let id = ctx.get(c"id")?;
    let asset = ctx.get(c"apk")?;
    if !manifest(data, id, asset, ctx.get(c"signer")?)? {
        return status(ctx, "invalid", "manifest_invalid");
    }
    let updated = asset.get(c"updated_at")?;
    let built = data.get(c"builtAt")?;
    let at = if stamp(updated)? { updated } else { built };
    fields(
        ctx,
        &[
            ("state", text(ctx, "available")?),
            ("downloadUrl", id.get(c"releaseUrl")?),
            ("versionName", data.get(c"versionName")?),
            ("versionCode", data.get(c"versionCode")?),
            ("size", asset.get(c"size")?),
            ("mtime", iso(at)?),
            ("sha256", data.get(c"sha256")?),
            ("signerSha256", data.get(c"signerSha256")?),
            ("gitCommit", data.get(c"gitCommit")?),
            ("builtAt", iso(built)?),
        ],
    )
}
fn lookup<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let release = parsed(a[0])?;
    let id = ctx.get(c"id")?;
    if !release.truthy()?
        || !release.get(c"tag_name")?.equals(id.get(c"tag")?)?
        || release.get(c"draft")?.is_true()?
        || release.get(c"prerelease")?.is_true()?
    {
        return status(ctx, "invalid", "release_invalid");
    }
    let apk = exact(release, APK, id.get(c"releaseUrl")?)?;
    let meta = exact(release, MANIFEST, id.get(c"manifestUrl")?)?;
    let (Some(apk), Some(meta)) = (apk, meta) else {
        return status(ctx, "missing", "asset_missing");
    };
    if meta.get(c"size")?.number()? > MAX_MANIFEST {
        return status(ctx, "missing", "asset_missing");
    }
    ctx.set(c"apk", apk)?;
    let response = async_result(ctx, || fetch(ctx, true))?;
    call(
        response,
        c"then",
        &[
            function(ctx, "inspectManifest", 1, 1, checked)?,
            function(ctx, "manifestFailed", 1, 1, |ctx, a| {
                failure(ctx, a[0], true)
            })?,
        ],
    )
}
fn inspect<'a>(ctx: L<'a>) -> Result<L<'a>> {
    let pin = local::signer(ctx.get(c"state")?.get(c"deps")?)?;
    if !pin.truthy()? {
        return resolved(status(ctx, "invalid", "signer_pin_invalid")?);
    }
    ctx.set(c"signer", pin)?;
    let release = async_result(ctx, || fetch(ctx, false))?;
    call(
        release,
        c"then",
        &[
            function(ctx, "inspectRelease", 1, 1, lookup)?,
            function(ctx, "releaseFailed", 1, 1, |ctx, a| {
                failure(ctx, a[0], false)
            })?,
        ],
    )
}
pub(super) fn resolve<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    if !id.get(c"valid")?.truthy()? {
        return resolved(status(s, "invalid_version", "invalid_version")?);
    }
    let version = id.get(c"version")?;
    let timestamp = now(s)?.number()?;
    let cache = s.get(c"cache")?;
    if cache.truthy()?
        && cache.get(c"version")?.equals(version)?
        && cache.get(c"expiresAt")?.number()? > timestamp
    {
        return resolved(cache.get(c"value")?);
    }
    let flight = s.get(c"inFlight")?;
    if flight.truthy()? && flight.get(c"version")?.equals(version)? {
        return Ok(flight.get(c"promise")?);
    }
    let ctx = fields(s, &[("state", s), ("id", id), ("version", version)])?;
    let result = then(inspect(ctx)?, ctx, |ctx, a| {
        let state = ctx.get(c"state")?;
        let value = a[0];
        let result = value.get(c"state")?;
        let ttl = if result.is_string("available")? {
            POSITIVE
        } else if result.is_string("missing")? || result.is_string("invalid")? {
            MISSING
        } else {
            ERROR_TTL
        };
        let cached = fields(
            ctx,
            &[
                ("version", ctx.get(c"version")?),
                ("value", value),
                ("expiresAt", num(ctx, now(state)?.number()? + ttl)?),
            ],
        )?;
        state.set(c"cache", cached)?;
        Ok(value)
    })?;
    let slot = fields(ctx, &[("version", version), ("promise", result)])?;
    s.set(c"inFlight", slot)?;
    ctx.set(c"slot", slot)?;
    let clear = function(ctx, "clearSlot", 0, 0, |ctx, _| {
        let state = ctx.get(c"state")?;
        if state.get(c"inFlight")?.equals(ctx.get(c"slot")?)? {
            state.set(c"inFlight", null(ctx)?)?
        }
        undef(ctx)
    })?;
    call(result, c"finally", &[clear])
}
