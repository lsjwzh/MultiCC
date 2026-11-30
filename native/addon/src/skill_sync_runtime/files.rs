//! Ownership of bundled copies and provider links is proven before replacing them.
use super::*;

fn join<'a>(s: L<'a>, parts: &[L<'a>]) -> Result<L<'a>> {
    call(s.get(c"path")?, c"join", parts)
}
fn exists<'a>(s: L<'a>, p: L<'a>) -> Result<bool> {
    call(s.get(c"fs")?, c"existsSync", &[p])?.truthy()
}
fn entries<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    call(s.get(c"fs")?, c"readdirSync", &[p])
}
fn version<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    let value = s.catch(|| {
        let file = join(s, &[p, text(s, ".skill-version")?])?;
        call(
            call(s.get(c"fs")?, c"readFileSync", &[file, text(s, "utf8")?])?,
            c"trim",
            &[],
        )
    })?;
    Ok(value.unwrap_or(null(s)?))
}
fn skill<'a>(s: L<'a>, p: L<'a>) -> Result<bool> {
    let check = s.catch(|| {
        let dir = call(s.get(c"fs")?, c"statSync", &[p])?;
        flag(
            s,
            call(dir, c"isDirectory", &[])?.truthy()?
                && exists(s, join(s, &[p, text(s, "SKILL.md")?])?)?,
        )
    })?;
    Ok(check.map(|v| v.truthy()).transpose()?.unwrap_or(false))
}
pub(super) fn names(s: L<'_>) -> Result<L<'_>> {
    let attempt = s.catch(|| {
        let shared = s.get(c"shared")?;
        let out = array(s)?;
        entries(s, shared)?.for_each(|name| {
            if !call(name, c"startsWith", &[text(s, ".")?])?.truthy()?
                && skill(s, join(s, &[shared, name])?)?
            {
                push(out, name)?
            }
            Ok(())
        })?;
        call(out, c"sort", &[])
    })?;
    Ok(attempt.unwrap_or(array(s)?))
}
fn remove_tree<'a>(s: L<'a>, p: L<'a>) -> Result<L<'a>> {
    call(
        s.get(c"fs")?,
        c"rmSync",
        &[
            p,
            fields(
                s,
                &[("recursive", flag(s, true)?), ("force", flag(s, true)?)],
            )?,
        ],
    )
}
fn mkdir<'a>(s: L<'a>, p: L<'a>) -> Result<()> {
    call(
        s.get(c"fs")?,
        c"mkdirSync",
        &[p, fields(s, &[("recursive", flag(s, true)?)])?],
    )?;
    Ok(())
}
pub(super) fn retire(s: L<'_>) -> Result<L<'_>> {
    let fs = s.get(c"fs")?;
    let path = s.get(c"path")?;
    let mut retired = 0;
    root(s)?.get(c"retired")?.for_each(|name| {
        let shared = join(s, &[s.get(c"shared")?, name])?;
        if !exists(s, shared)? || version(s, shared)?.nullish()? {
            return Ok(());
        }
        s.get(c"providers")?.for_each(|p| {
            let dir = p.get(c"dir")?;
            let entry = join(s, &[dir, name])?;
            s.catch(|| {
                if call(call(fs, c"lstatSync", &[entry])?, c"isSymbolicLink", &[])?.truthy()? {
                    let target = call(
                        path,
                        c"resolve",
                        &[dir, call(fs, c"readlinkSync", &[entry])?],
                    )?;
                    if target.equals(shared)?
                        || call(
                            target,
                            c"startsWith",
                            &[cat(s, &[shared, path.get(c"sep")?])?],
                        )?
                        .truthy()?
                    {
                        call(fs, c"unlinkSync", &[entry])?;
                    }
                }
                undef(s)
            })?;
            Ok(())
        })?;
        match remove_tree(s, shared) {
            Ok(_) => {
                retired += 1;
                message(
                    s,
                    c"log",
                    format!("[multicc/skills] retired bundled {}", super::s(name)?),
                )?
            }
            Err(e) => {
                let why = safe(s, caught_value(s, e)?)?;
                message(
                    s,
                    c"warn",
                    format!(
                        "[multicc/skills] retire bundled {} failed: {}",
                        super::s(name)?,
                        super::s(why)?
                    ),
                )?
            }
        }
        Ok(())
    })?;
    num(s, retired.into())
}
fn modes<'a>(s: L<'a>, dest: L<'a>, scripts: bool) -> Result<L<'a>> {
    let fs = s.get(c"fs")?;
    let dir = join(
        s,
        &[dest, text(s, if scripts { "scripts" } else { "bin" })?],
    )?;
    entries(s, dir)?.for_each(|name| {
        let file = join(s, &[dir, name])?;
        if scripts {
            s.catch(|| {
                if root(s)?
                    .get(c"shebang")?
                    .call_plain(&[fs, file])?
                    .truthy()?
                {
                    call(fs, c"chmodSync", &[file, num(s, 493.)?])?;
                }
                undef(s)
            })?;
        } else {
            call(fs, c"chmodSync", &[file, num(s, 493.)?])?;
        }
        Ok(())
    })?;
    undef(s)
}
pub(super) fn install(s: L<'_>) -> Result<L<'_>> {
    retire(s)?;
    let source_root = join(s, &[s.get(c"rootDir")?, text(s, "skills")?])?;
    let Some(items) = s.catch(|| entries(s, source_root))? else {
        return num(s, 0.);
    };
    let shared = s.get(c"shared")?;
    let fs = s.get(c"fs")?;
    let mut installed = 0;
    items.for_each(|name| {
        let result = (|| -> Result<()> {
            let source = join(s, &[source_root, name])?;
            if !skill(s, source)? {
                return Ok(());
            }
            let dest = join(s, &[shared, name])?;
            if exists(s, dest)? {
                let current = version(s, dest)?;
                if current.equals(version(s, source)?)? {
                    return Ok(());
                }
                if current.nullish()? {
                    return message(s, c"warn", format!(
                        "[multicc/skills] bundled {} skipped: {} exists without .skill-version (user content not overwritten)",
                        super::s(name)?, super::s(dest)?
                    ));
                }
            }
            mkdir(s, shared)?;
            remove_tree(s, dest)?;
            let options = fields(s, &[("recursive", flag(s, true)?)])?;
            call(fs, c"cpSync", &[source, dest, options])?;
            s.catch(|| modes(s, dest, false))?;
            s.catch(|| modes(s, dest, true))?;
            installed += 1;
            message(s, c"log", format!(
                "[multicc/skills] imported bundled -> ~/.agents/skills/{}", super::s(name)?
            ))
        })();
        if let Err(error) = result {
            let reason = safe(s, caught_value(s, error)?)?;
            message(s, c"warn", format!(
                "[multicc/skills] install bundled {} failed: {}", super::s(name)?, super::s(reason)?
            ))?;
        }
        Ok(())
    })?;
    num(s, installed.into())
}
fn increment(rec: L<'_>, key: &'static std::ffi::CStr) -> Result<()> {
    rec.set(key, add_number(rec.get(key)?, 1.)?)
}
fn sync_link<'a>(s: L<'a>, p: L<'a>, name: L<'a>, counts: L<'a>) -> Result<()> {
    let converter = s.get(c"skillConverter")?;
    let fs = s.get(c"fs")?;
    let provider = p.get(c"name")?;
    if !skill(s, join(s, &[s.get(c"shared")?, name])?)? {
        return Ok(());
    }
    if !provider.is_string("claude")? && !provider.is_string("agy")? {
        let conversion = call(converter, c"ensureSkillConverted", &[name])?;
        if length(conversion.get(c"mechanical")?)? > 0 {
            increment(counts, c"converted")?
        }
    }
    let target = call(converter, c"getLinkTarget", &[name, provider])?;
    if !target.truthy()? {
        return Ok(());
    }
    let dest = join(s, &[p.get(c"dir")?, name])?;
    let same = s.catch(|| {
        let link = call(call(fs, c"lstatSync", &[dest])?, c"isSymbolicLink", &[])?.truthy()?;
        flag(
            s,
            link && call(fs, c"realpathSync", &[dest])?.equals(call(
                fs,
                c"realpathSync",
                &[target],
            )?)?,
        )
    })?;
    if same.map(|v| v.truthy()).transpose()?.unwrap_or(false) {
        return Ok(());
    }
    if exists(s, dest)?
        && !call(call(fs, c"lstatSync", &[dest])?, c"isSymbolicLink", &[])?.truthy()?
    {
        if version(s, dest)?.nullish()? {
            return Ok(());
        }
        if s.catch(|| remove_tree(s, dest))?.is_none() {
            increment(counts, c"skipped")?;
            return Ok(());
        }
    }
    s.catch(|| call(fs, c"unlinkSync", &[dest]))?;
    match call(fs, c"symlinkSync", &[target, dest]) {
        Ok(_) => increment(counts, c"linked")?,
        Err(e) => {
            let reason = safe(s, caught_value(s, e)?)?;
            message(
                s,
                c"warn",
                format!(
                    "[multicc/skills] symlink {} ← {}: {}",
                    super::s(provider)?,
                    super::s(name)?,
                    super::s(reason)?
                ),
            )?;
            increment(counts, c"skipped")?;
        }
    }
    Ok(())
}
pub(super) fn sync(s: L<'_>) -> Result<L<'_>> {
    let counts = obj(s)?;
    let providers = s.get(c"providers")?;
    let zero = num(s, 0.)?;
    providers.for_each(|p| {
        counts.set_key(
            p.get(c"name")?,
            fields(
                s,
                &[("linked", zero), ("skipped", zero), ("converted", zero)],
            )?,
        )
    })?;
    let partial = fields(
        s,
        &[
            ("linkCount", zero),
            ("skipCount", zero),
            ("convCount", zero),
            ("providers", counts),
        ],
    )?;
    let Some(items) = s.catch(|| entries(s, s.get(c"shared")?))? else {
        return record(s, partial);
    };
    providers.for_each(|p| {
        let c = counts.get_key(p.get(c"name")?)?;
        mkdir(s, p.get(c"dir")?)?;
        let protected = s
            .global()?
            .get(c"Set")?
            .construct(&[or(p.get(c"protectedSubdirs")?, array(s)?)?])?;
        items.for_each(|name| {
            if !has(protected, name)? {
                sync_link(s, p, name, c)?
            }
            Ok(())
        })
    })?;
    values(counts)?.for_each(|c| {
        for (k, from) in [
            (c"linkCount", c"linked"),
            (c"skipCount", c"skipped"),
            (c"convCount", c"converted"),
        ] {
            partial.set(k, add_number(partial.get(k)?, c.get(from)?.number()?)?)?
        }
        Ok(())
    })?;
    let (linked, skipped, converted) = (
        partial.get(c"linkCount")?.number()?,
        partial.get(c"skipCount")?.number()?,
        partial.get(c"convCount")?.number()?,
    );
    if linked + skipped + converted > 0. {
        message(s,c"log",format!("[multicc/skills] shared sync: {linked} linked, {skipped} skipped, {converted} converted"))?
    }
    record(s, partial)
}
