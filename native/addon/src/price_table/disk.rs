use super::*;
fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|e| napi::Error::from_reason(e.to_string()))
}
fn read<'a>(s: L<'a>, file: L<'a>) -> Result<L<'a>> {
    if yes(s, c"fs")? {
        call(s.get(c"fs")?, c"readFileSync", &[file, text(s, "utf8")?])
    } else {
        text(
            s,
            &String::from_utf8_lossy(&io(std::fs::read(fold_string(file)?))?),
        )
    }
}
fn mtime_raw<'a>(s: L<'a>, file: L<'a>) -> Result<L<'a>> {
    if yes(s, c"fs")? {
        let stat = call(s.get(c"fs")?, c"statSync", &[file])?;
        fallback(
            s.global()?
                .get(c"Number")?
                .call_plain(&[stat.get(c"mtimeMs")?])?,
            V::Number(0.),
        )
    } else {
        let at = io(std::fs::metadata(fold_string(file)?))?
            .modified()
            .unwrap_or(std::time::UNIX_EPOCH);
        let ms = match at.duration_since(std::time::UNIX_EPOCH) {
            Ok(v) => v.as_secs_f64() * 1000.,
            Err(e) => -e.duration().as_secs_f64() * 1000.,
        };
        num(s, ms)
    }
}
pub(super) fn mtime<'a>(s: L<'a>, file: L<'a>) -> Result<L<'a>> {
    Ok(s.catch(|| mtime_raw(s, file))?.unwrap_or(num(s, 0.)?))
}
pub(super) fn meta(s: L<'_>) -> Result<L<'_>> {
    Ok(s.catch(|| {
        let value = json_call(s, c"parse", read(s, s.get(c"metaFile")?)?)?;
        if value.truthy()? && object(value)? && !value.is_array()? {
            Ok(value)
        } else {
            null(s)
        }
    })?
    .unwrap_or(null(s)?))
}
fn fetched<'a>(s: L<'a>, source: L<'a>, file: L<'a>, at: L<'a>) -> Result<L<'a>> {
    if source.is_string("models.dev")? {
        let meta = meta(s)?;
        if meta.truthy()?
            && meta.get(c"fetchedAt")?.kind()? == sys::ValueType::napi_string
            && finite(call(
                s.global()?.get(c"Date")?,
                c"parse",
                &[meta.get(c"fetchedAt")?],
            )?)?
        {
            return meta.get(c"fetchedAt");
        }
    }
    let at = if at.truthy()? { at } else { mtime(s, file)? };
    if at.truthy()? {
        iso(s, at)
    } else {
        null(s)
    }
}
pub(super) fn apply<'a>(
    s: L<'a>,
    catalog: L<'a>,
    source: L<'a>,
    file: L<'a>,
    at: L<'a>,
    persisted: bool,
) -> Result<()> {
    s.set(c"index", index::build(catalog)?)?;
    s.set(c"source", source)?;
    s.set(c"sourceFile", file)?;
    let at = if at.truthy()? { at } else { mtime(s, file)? };
    s.set(c"sourceMtimeMs", at)?;
    s.set(c"fetchedAt", fetched(s, source, file, at)?)?;
    s.set(c"persisted", flag(s, persisted)?)?;
    Ok(())
}
fn candidates(s: L<'_>) -> Result<Vec<(&'static str, L<'_>)>> {
    Ok(vec![
        ("models.dev", s.get(c"cacheFile")?),
        ("opencode-cache", s.get(c"opencodeCachePath")?),
        ("seed", s.get(c"seedPath")?),
    ])
}
fn try_load<'a>(s: L<'a>, source: &str, file: L<'a>) -> Result<bool> {
    if !file.truthy()? {
        return Ok(false);
    }
    let read = (|| -> Result<(L<'a>, L<'a>)> {
        let catalog = json_call(s, c"parse", read(s, file)?)?;
        let at = mtime(s, file)?;
        Ok((catalog, at))
    })();
    let (catalog, at) = match read {
        Ok(v) => v,
        Err(e) => {
            let e = s.exception_value()?.unwrap_or(error_value(s, &e.reason)?);
            let exists = if yes(s, c"fs")? {
                let fs = s.get(c"fs")?;
                yes(fs, c"existsSync")? && call(fs, c"existsSync", &[file])?.truthy()?
            } else {
                std::path::Path::new(&fold_string(file)?).exists()
            };
            if exists {
                log(
                    s,
                    c"warn",
                    text(
                        s,
                        &format!(
                            "pricing: cannot read {}: {}",
                            fold_string(file)?,
                            fold_string(message(e)?)?
                        ),
                    )?,
                )?;
                if !yes(s, c"lastError")? {
                    error_record(s, e)?;
                }
            }
            return Ok(false);
        }
    };
    if !catalog.truthy()? || !object(catalog)? || catalog.is_array()? || count(catalog)? == 0. {
        return Ok(false);
    }
    apply(s, catalog, text(s, source)?, file, at, true)?;
    Ok(true)
}
fn load(s: L<'_>) -> Result<()> {
    for (source, file) in candidates(s)? {
        if try_load(s, source, file)? {
            return Ok(());
        }
    }
    s.set(c"index", index::build(fields(s, &[])?)?)?;
    for k in [c"source", c"sourceFile", c"fetchedAt"] {
        s.set(k, null(s)?)?;
    }
    s.set(c"sourceMtimeMs", num(s, 0.)?)?;
    Ok(())
}
pub(super) fn ensure(s: L<'_>) -> Result<L<'_>> {
    if yes(s, c"loaded")? {
        return undef(s);
    }
    s.set(c"loaded", flag(s, true)?)?;
    load(s)?;
    s.set(c"lastStatCheckAt", clock(s)?)?;
    undef(s)
}
pub(super) fn reload(s: L<'_>) -> Result<()> {
    let now = clock(s)?;
    if now.number()? - s.get(c"lastStatCheckAt")?.number()? < 60000. {
        return Ok(());
    }
    s.set(c"lastStatCheckAt", now)?;
    if s.get(c"source")?.is_string("models.dev")? && !yes(s, c"persisted")? {
        return Ok(());
    }
    for (_, file) in candidates(s)? {
        if !file.truthy()? {
            continue;
        }
        let selected = if yes(s, c"fs")? {
            let fs = s.get(c"fs")?;
            let stat = match s.catch(|| call(fs, c"statSync", &[file]))? {
                Some(v) => v,
                None => continue,
            };
            if !stat.truthy()? || !call(stat, c"isFile", &[])?.truthy()? {
                continue;
            }
            fallback(
                s.global()?
                    .get(c"Number")?
                    .call_plain(&[stat.get(c"mtimeMs")?])?,
                V::Number(0.),
            )?
        } else {
            let Some(info) = s.catch(|| Ok(io(std::fs::metadata(fold_string(file)?))?))? else {
                continue;
            };
            if !info.is_file() {
                continue;
            }
            mtime(s, file)?
        };
        if file.equals(s.get(c"sourceFile")?)?
            && selected.number()? <= s.get(c"sourceMtimeMs")?.number()?
        {
            return Ok(());
        }
        load(s)?;
        return Ok(());
    }
    Ok(())
}
pub(super) fn atomic<'a>(s: L<'a>, file: L<'a>, data: L<'a>) -> Result<()> {
    let dir = path(s, c"dirname", &[file])?;
    if yes(s, c"fs")? {
        call(
            s.get(c"fs")?,
            c"mkdirSync",
            &[dir, fields(s, &[("recursive", flag(s, true)?)])?],
        )?;
    } else {
        io(std::fs::create_dir_all(fold_string(dir)?))?;
    }
    let temp = text(
        s,
        &format!(
            "{}.tmp-{}-{}",
            fold_string(file)?,
            fold_string(s.get(c"ports")?.get(c"process")?.get(c"pid")?)?,
            fold_string(call(s.global()?.get(c"Date")?, c"now", &[])?)?
        ),
    )?;
    if yes(s, c"fs")? {
        call(s.get(c"fs")?, c"writeFileSync", &[temp, data])?;
        call(s.get(c"fs")?, c"renameSync", &[temp, file])?;
    } else {
        io(std::fs::write(
            fold_string(temp)?,
            fold_string(data)?.as_bytes(),
        ))?;
        io(std::fs::rename(fold_string(temp)?, fold_string(file)?))?;
    }
    Ok(())
}
