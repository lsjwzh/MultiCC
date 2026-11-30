//! Versioned local and remote APK selection. Remote availability requires a
//! matching uploaded asset, strict manifest and the pinned signing certificate.
mod local;
mod remote;
use crate::event_push_ports::util::*;
use napi_derive::napi;
const OWNER: &str = "lsjwzh";
const REPO: &str = "MultiCC";
const APK: &str = "multicc.apk";
const MANIFEST: &str = "multicc.apk.json";
const VERSION: &str = r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$";
const HASH: &str = "^[a-f0-9]{64}$";
const MAX_MANIFEST: f64 = 16384.;
const POSITIVE: f64 = 3600000.;
const MISSING: f64 = 60000.;
const ERROR_TTL: f64 = 30000.;
fn positive(v: L<'_>) -> Result<bool> {
    Ok(safe_integer(v)? && v.number()? > 0.)
}
fn current<'a>(v: L<'a>, target: L<'a>) -> Result<bool> {
    Ok(target.truthy()?
        && v.get(c"versionName")?.equals(target.get(c"versionName")?)?
        && v.get(c"versionCode")?.equals(target.get(c"versionCode")?)?)
}
fn status<'a>(p: L<'a>, state: &str, reason: &str) -> Result<L<'a>> {
    fields(
        p,
        &[("state", text(p, state)?), ("reason", text(p, reason)?)],
    )
}
fn remote_info<'a>(ctx: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let out = ctx.get(c"result")?;
    let release = a[0];
    let state = release.get(c"state")?;
    out.set(c"remoteState", state)?;
    if release.get(c"reason")?.truthy()? {
        out.set(c"remoteReason", release.get(c"reason")?)?
    }
    if state.is_string("available")? {
        out.set(c"exists", flag(ctx, true)?)?;
        out.set(c"source", text(ctx, "release")?)?;
        for key in [
            c"downloadUrl",
            c"versionName",
            c"versionCode",
            c"size",
            c"mtime",
            c"sha256",
            c"signerSha256",
            c"gitCommit",
            c"builtAt",
        ] {
            out.set(key, release.get(key)?)?
        }
        out.set(
            c"current",
            flag(ctx, current(release, ctx.get(c"target")?)?)?,
        )?;
    }
    Ok(out)
}
fn information(s: L<'_>) -> Result<L<'_>> {
    let deps = s.get(c"deps")?;
    let id = local::identity(deps)?;
    let target = local::target(deps)?;
    let local = local::local(deps, target)?;
    let f = flag(s, false)?;
    let n = null(s)?;
    let out = fields(
        s,
        &[
            ("exists", f),
            ("localExists", f),
            ("source", n),
            ("downloadUrl", n),
            ("releaseTag", id.get(c"tag")?),
            ("releaseUrl", id.get(c"releaseUrl")?),
            (
                "remoteState",
                text(
                    s,
                    if id.get(c"valid")?.truthy()? {
                        "not_checked"
                    } else {
                        "invalid_version"
                    },
                )?,
            ),
            ("current", f),
            ("localCurrent", f),
        ],
    )?;
    if target.truthy()? {
        out.set(c"targetVersionName", target.get(c"versionName")?)?;
        out.set(c"targetVersionCode", target.get(c"versionCode")?)?;
    }
    if local.get(c"localExists")?.truthy()? {
        out.set(c"exists", flag(s, true)?)?;
        out.set(c"localExists", flag(s, true)?)?;
        out.set(c"source", text(s, "local")?)?;
        out.set(c"downloadUrl", text(s, "/multicc.apk")?)?;
        out.set(c"remoteState", text(s, "skipped_local")?)?;
        out.set(c"current", local.get(c"localCurrent")?)?;
        for key in [c"localCurrent", c"size", c"mtime"] {
            out.set(key, local.get(key)?)?;
        }
        for key in [c"versionName", c"versionCode"] {
            let v = local.get(key)?;
            if v.truthy()? {
                out.set(key, v)?;
            }
        }
        return Ok(out);
    }
    then(
        remote::resolve(s, id)?,
        fields(s, &[("result", out), ("target", target)])?,
        remote_info,
    )
}
fn missing(res: L<'_>) -> Result<L<'_>> {
    call(
        res,
        c"set",
        &[text(res, "Cache-Control")?, text(res, "no-store")?],
    )?;
    call(call(res, c"status", &[num(res, 404.)?])?, c"end", &[])
}
fn download<'a>(s: L<'a>, res: L<'a>, next: L<'a>) -> Result<L<'a>> {
    let deps = s.get(c"deps")?;
    let id = local::identity(deps)?;
    let local = local::local(deps, local::target(deps)?)?;
    if local.get(c"localExists")?.truthy()? {
        return next.call_plain(&[]);
    }
    if !id.get(c"valid")?.truthy()? {
        return missing(res);
    }
    then(
        remote::resolve(s, id)?,
        fields(s, &[("res", res), ("id", id)])?,
        |ctx, a| {
            let res = ctx.get(c"res")?;
            let state = a[0].get(c"state")?;
            let candidate = if state.is_string("available")? {
                a[0].get(c"downloadUrl")?
            } else if state.is_string("unknown")? {
                ctx.get(c"id")?.get(c"releaseUrl")?
            } else {
                null(ctx)?
            };
            if !candidate.truthy()? {
                return missing(res);
            }
            call(
                res,
                c"set",
                &[
                    text(res, "Cache-Control")?,
                    text(res, "no-store, no-cache, must-revalidate")?,
                ],
            )?;
            call(
                res,
                c"set",
                &[text(res, "Referrer-Policy")?, text(res, "no-referrer")?],
            )?;
            call(res, c"redirect", &[num(res, 302.)?, candidate])
        },
    )
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let deps = or(a[0], obj(ports)?)?;
    for key in [c"fs", c"path", c"https", c"rootDir"] {
        if !deps.get(key)?.truthy()? {
            return Err(ports.type_error("APK distribution requires fs, path, https, and rootDir"));
        }
    }
    let now = default_function(
        ports,
        deps.get(c"now")?,
        ports.global()?.get(c"Date")?.get(c"now")?,
    )?;
    let s = fields(
        ports,
        &[
            ("deps", deps),
            ("now", now),
            ("cache", null(deps)?),
            ("inFlight", null(deps)?),
            ("requestText", ports.get(c"requestText")?),
        ],
    )?;
    methods(
        s,
        &[
            ("info", 0, |s, _| async_result(s, || information(s))),
            ("downloadHandler", 3, |s, a| {
                async_result(s, || download(s, a[1], a[2]))
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn apk_distribution_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let api = methods(
        p,
        &[
            ("releaseIdentity", 1, |_, a| local::identity(a[0])),
            ("targetVersion", 1, |_, a| local::target(a[0])),
            ("expectedSignerSha256", 1, |_, a| local::signer(a[0])),
            ("readLocalApk", 2, |_, a| local::local(a[0], a[1])),
            ("validManifest", 4, |p, a| {
                flag(p, remote::manifest(a[0], a[1], a[2], a[3])?)
            }),
            ("createApkDistribution", 1, create),
        ],
    )?;
    for (k, v) in [
        (c"OWNER", OWNER),
        (c"REPOSITORY", REPO),
        (c"APK_NAME", APK),
        (c"MANIFEST_NAME", MANIFEST),
    ] {
        api.set(k, text(p, v)?)?
    }
    for (k, v) in [
        (c"POSITIVE_TTL_MS", POSITIVE),
        (c"MISSING_TTL_MS", MISSING),
        (c"ERROR_TTL_MS", ERROR_TTL),
    ] {
        api.set(k, num(p, v)?)?
    }
    api.set(c"STRICT_VERSION", regex(p, VERSION, "")?)?;
    Ok(api.raw())
}
