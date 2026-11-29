use super::*;

fn join<'a>(deps: L<'a>, parts: &[&str]) -> Result<L<'a>> {
    let mut args = vec![deps.get(c"rootDir")?];
    for part in parts {
        args.push(text(deps, part)?);
    }
    call(deps.get(c"path")?, c"join", &args)
}
fn read<'a>(deps: L<'a>, file: L<'a>) -> Result<L<'a>> {
    call(
        deps.get(c"fs")?,
        c"readFileSync",
        &[file, text(file, "utf8")?],
    )
}
fn stat<'a>(deps: L<'a>, file: L<'a>) -> Result<L<'a>> {
    call(deps.get(c"fs")?, c"lstatSync", &[file])
}
fn regular(stat: L<'_>, limit: f64) -> Result<bool> {
    Ok(call(stat, c"isFile", &[])?.truthy()?
        && stat.get(c"size")?.number()? > 0.
        && stat.get(c"size")?.number()? <= limit)
}
pub(super) fn identity(deps: L<'_>) -> Result<L<'_>> {
    let valid = deps.catch(|| {
        let package = parse(read(deps, join(deps, &["package.json"])?)?)?;
        let v = package.get(c"version")?;
        if v.kind()? != sys::ValueType::napi_string {
            return null(deps);
        }
        let v = call(v, c"trim", &[])?;
        if !matches(v, VERSION)? {
            return null(deps);
        }
        let ver = s(v)?;
        let tag = format!("v{ver}");
        let base = format!("https://github.com/{OWNER}/{REPO}/releases/download/{tag}");
        fields(
            deps,
            &[
                ("valid", flag(deps, true)?),
                ("version", v),
                ("tag", text(deps, &tag)?),
                ("releaseUrl", text(deps, &format!("{base}/{APK}"))?),
                ("manifestUrl", text(deps, &format!("{base}/{MANIFEST}"))?),
                (
                    "apiUrl",
                    text(
                        deps,
                        &format!("https://api.github.com/repos/{OWNER}/{REPO}/releases/tags/{tag}"),
                    )?,
                ),
            ],
        )
    })?;
    if let Some(v) = valid {
        if v.truthy()? {
            return Ok(v);
        }
    }
    let n = null(deps)?;
    fields(
        deps,
        &[
            ("valid", flag(deps, false)?),
            ("version", n),
            ("tag", n),
            ("releaseUrl", n),
            ("manifestUrl", n),
        ],
    )
}
pub(super) fn target(deps: L<'_>) -> Result<L<'_>> {
    let v = deps.catch(|| {
        let raw = read(deps, join(deps, &["app", "pubspec.yaml"])?)?;
        let hits = call(
            raw,
            c"match",
            &[regex(deps, r"^\s*version:\s*([^\s+]+)\+(\d+)\s*$", "m")?],
        )?;
        if !hits.truthy()? {
            return null(deps);
        }
        let code = num(deps, hits.element(2)?.number()?)?;
        if !positive(code)? {
            return null(deps);
        }
        fields(
            deps,
            &[("versionName", hits.element(1)?), ("versionCode", code)],
        )
    })?;
    Ok(v.unwrap_or(null(deps)?))
}
pub(super) fn signer(deps: L<'_>) -> Result<L<'_>> {
    let v = deps.catch(|| {
        let path = join(deps, &["app", "android", "release-cert.sha256"])?;
        if !regular(stat(deps, path)?, 256.)? {
            return null(deps);
        }
        let pin = call(call(read(deps, path)?, c"trim", &[])?, c"toLowerCase", &[])?;
        if matches(pin, HASH)? {
            Ok(pin)
        } else {
            null(deps)
        }
    })?;
    Ok(v.unwrap_or(null(deps)?))
}
pub(super) fn local<'a>(deps: L<'a>, target: L<'a>) -> Result<L<'a>> {
    let path = join(deps, &["public", APK])?;
    let result = fields(
        deps,
        &[
            ("localExists", flag(deps, false)?),
            ("localCurrent", flag(deps, false)?),
            ("apkPath", path),
        ],
    )?;
    let package = deps.catch(|| {
        let file = stat(deps, path)?;
        if !regular(file, f64::INFINITY)? {
            return flag(deps, false);
        }
        result.set(c"localExists", flag(deps, true)?)?;
        result.set(c"size", file.get(c"size")?)?;
        result.set(c"mtime", call(file.get(c"mtime")?, c"toISOString", &[])?)?;
        flag(deps, true)
    })?;
    if !package.map(|v| v.truthy()).transpose()?.unwrap_or(false) {
        return Ok(result);
    }
    let found = deps.catch(|| {
        let meta = cat(deps, &[path, text(deps, ".json")?])?;
        if !regular(stat(deps, meta)?, MAX_MANIFEST)? {
            return flag(deps, false);
        }
        let data = parse(read(deps, meta)?)?;
        let version = data.get(c"versionName")?;
        if version.kind()? == sys::ValueType::napi_string {
            let name = call(version, c"trim", &[])?;
            if name.truthy()? {
                result.set(c"versionName", slice(name, 0., Some(80.))?)?
            }
        }
        let code = num(deps, data.get(c"versionCode")?.number()?)?;
        if positive(code)? {
            result.set(c"versionCode", code)?
        }
        flag(deps, true)
    })?;
    if let Some(v) = found {
        if v.is_false()? {
            return Ok(result);
        }
    }
    result.set(c"localCurrent", flag(deps, current(result, target)?)?)?;
    Ok(result)
}
