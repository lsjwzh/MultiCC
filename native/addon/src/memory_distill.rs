//! Keep caller-owned V8 coercions in order while applying the native text
//! cleanup, similarity metric and markdown structure.
use crate::host_api::*;
use multicc_core::{js::JsString as S, memory_distill};
use napi_derive::napi;

const DEFAULT_MAX_AUTO_LINES: f64 = 24.;

fn units(v: L<'_>) -> Result<S> {
    v.string()?
        .ok_or_else(|| v.type_error("expected memory text"))
}

fn clean(v: L<'_>) -> Result<L<'_>> {
    let input = if v.nullish()? { text(v, "")? } else { v };
    v.from_value(&memory_distill::clean(&units(string(input)?)?).map_or(V::Null, V::String))
}

fn trimmed(v: L<'_>) -> Result<L<'_>> {
    call(string(fallback(v, "".into())?)?, c"trim", &[])
}

fn merge<'a>(p: L<'a>, args: &mut [L<'a>]) -> Result<L<'a>> {
    let max = with_default(
        crate::js_iteration::read(default_object(args[2])?, c"maxAutoLines")?,
        num(p, DEFAULT_MAX_AUTO_LINES)?,
    )?;
    let content = trimmed(args[0])?;
    let candidate = args[1];
    let line = S::concat(&[&"- ".into(), &candidate.coerce_string()?]);
    let (body, replaced) = memory_distill::merge(
        units(content)?.trim(),
        line,
        || units(string(fallback(candidate, "".into())?)?),
        || Ok::<_, napi::Error>(-max.number()?),
    )?;
    fields(
        p,
        &[
            ("content", p.from_value(&V::String(body))?),
            ("replaced", flag(p, replaced)?),
        ],
    )
}

#[napi]
pub fn task_distill_host(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let api = defaulted_methods(
        ports,
        &[
            ("cleanMemoryCandidate", 1, 1, |_, a| clean(a[0])),
            ("similar", 2, 2, |p, a| {
                let left = trimmed(a[0])?;
                let right = trimmed(a[1])?;
                flag(p, memory_distill::similar(&units(left)?, &units(right)?))
            }),
            ("mergeAutoSection", 2, 3, merge),
            ("createTaskMemoryDistiller", 1, 1, |p, a| {
                create_distiller(a[0], p, a[0])
            }),
            ("createHostTaskMemoryDistiller", 1, 1, |p, a| {
                create_distiller(a[0], p, a[0].get(c"folderMemory")?)
            }),
        ],
    )?;
    api.set(c"AUTO_SECTION", text(ports, memory_distill::SECTION)?)?;
    api.set(
        c"DEFAULT_MAX_AUTO_LINES",
        num(ports, DEFAULT_MAX_AUTO_LINES)?,
    )?;
    Ok(api.raw())
}

fn create_distiller<'a>(deps: L<'a>, ports: L<'a>, files: L<'a>) -> Result<L<'a>> {
    let max = deps.get(c"maxAutoLines")?;
    let max = if call(deps.global()?.get(c"Number")?, c"isInteger", &[max])?.is_true()?
        && deps.get(c"maxAutoLines")?.positive()?
    {
        deps.get(c"maxAutoLines")?
    } else {
        num(deps, DEFAULT_MAX_AUTO_LINES)?
    };
    let path = deps.get(c"path")?;
    let path = if path.truthy()? {
        path
    } else {
        ports.get(c"path")?
    };
    let fs = ports.get(c"fs")?;
    let fs = if deps.get(c"fs")?.truthy()? && !deps.get(c"fs")?.equals(fs)? {
        deps.get(c"fs")?
    } else {
        undef(deps)?
    };
    let logger = deps.get(c"logger")?;
    let logger = if logger.truthy()? {
        logger
    } else {
        ports.get(c"logger")?
    };
    let p = fields(
        deps,
        &[
            ("deps", files),
            ("max", max),
            ("path", path),
            ("fs", fs),
            ("logger", logger),
        ],
    )?;
    fields(deps, &[("record", task_memory_record(p)?)])
}

/// Run the host's task-directory lookup against its current memory view. Only
/// the default filesystem takes the Rust path; injected hosts keep their I/O.
#[napi]
pub fn task_memory_recorder(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(task_memory_record(L::new(&env, ports))?.raw())
}

fn task_memory_record(p: L<'_>) -> Result<L<'_>> {
    use crate::host_methods::function;
    function(p, "record", 1, 1, |p, a| {
        let request = a[0];
        let dir_id = request.get(c"dirId")?;
        let task_id = request.get(c"taskId")?;
        let input = request.get(c"text")?;
        let raw = if input.nullish()? {
            S::new()
        } else {
            string(input)?.coerce_string()?
        };
        let Some(clean) = memory_distill::clean(&raw) else {
            return flag(p, false);
        };
        if !dir_id.truthy()? || !task_id.truthy()? {
            return flag(p, false);
        }
        let persist: Result<bool> = (|| {
            let deps = p.get(c"deps")?;
            let dir = call(deps, c"taskDir", &[dir_id, task_id])?;
            if !dir.truthy()? {
                return Ok(false);
            }
            let file = call(p.get(c"path")?, c"join", &[dir, text(p, "MEMORY.md")?])?;
            let files = call(deps, c"listFiles", &[dir])?;
            let mut existing = S::new();
            files.for_each_while(|entry| {
                if entry.get(c"name")?.is_string("MEMORY.md")? {
                    existing = string(fallback(entry.get(c"content")?, "".into())?)?
                        .coerce_string()?
                        .trim();
                    Ok(false)
                } else {
                    Ok(true)
                }
            })?;
            let tag = request.get(c"tag")?;
            let tag = if tag.undefined()? {
                "aux".into()
            } else {
                tag.coerce_string()?
            };
            let candidate = S::concat(&[&"[".into(), &tag, &"] ".into(), &clean]);
            let line = S::concat(&[&"- ".into(), &candidate]);
            let (body, _) = memory_distill::merge(
                existing,
                line,
                || Ok::<_, napi::Error>(candidate.clone()),
                || Ok(-p.get(c"max")?.number()?),
            )?;
            let fs = p.get(c"fs")?;
            if fs.undefined()? {
                let path = std::path::PathBuf::from(file.coerce_string()?.to_string_lossy());
                write_memory(&path, &body.to_string_lossy())
                    .map_err(|e| crate::node_fs_error::throw(p, &e, "write", Some(&path), None))?;
            } else {
                call(
                    fs,
                    c"mkdirSync",
                    &[dir, fields(p, &[("recursive", flag(p, true)?)])?],
                )?;
                let now = call(p.global()?.get(c"Date")?, c"now", &[])?
                    .coerce_string()?
                    .to_string_lossy();
                let temp = text(
                    p,
                    &format!(
                        "{}.tmp-{}-{now}",
                        file.coerce_string()?.to_string_lossy(),
                        std::process::id()
                    ),
                )?;
                call(
                    fs,
                    c"writeFileSync",
                    &[temp, p.from_value(&V::String(body))?, text(p, "utf8")?],
                )?;
                call(fs, c"renameSync", &[temp, file])?;
            }
            Ok(true)
        })();
        match persist {
            Ok(written) => flag(p, written),
            Err(e) => {
                let message = match p.exception_value()? {
                    Some(e) => {
                        let m = e.optional(c"message")?;
                        if m.truthy()? {
                            m
                        } else {
                            string(e)?
                        }
                    }
                    None => text(p, &e.reason)?,
                };
                let logger = p.get(c"logger")?;
                if !logger.get(c"warn")?.nullish()? {
                    call(
                        logger,
                        c"warn",
                        &[
                            text(p, "task_memory_distill_failed")?,
                            fields(
                                p,
                                &[("dirId", dir_id), ("taskId", task_id), ("error", message)],
                            )?,
                        ],
                    )?;
                }
                flag(p, false)
            }
        }
    })
}

fn write_memory(path: &std::path::Path, body: &str) -> std::io::Result<()> {
    use std::{
        fs,
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    fs::create_dir_all(parent)?;
    loop {
        let temp = parent.join(format!(
            "MEMORY.md.tmp-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let mut out = match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
        {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => result?,
        };
        let result = out.write_all(body.as_bytes());
        drop(out);
        let result = result.and_then(|_| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        return result;
    }
}
