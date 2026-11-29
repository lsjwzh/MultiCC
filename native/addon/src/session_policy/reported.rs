use super::*;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
};

fn last_model(input: &str) -> Option<String> {
    input.lines().rev().find_map(|line| {
        let v: serde_json::Value = serde_json::from_str(line).ok()?;
        if v["type"] != "assistant" {
            return None;
        }
        v["message"]["model"]
            .as_str()
            .filter(|m| !m.is_empty() && !m.contains("<synthetic>"))
            .map(str::to_owned)
    })
}
const TAIL: u64 = 256 * 1024;
#[napi]
pub async fn reported_model_tails(
    projects: String,
    ids: Vec<String>,
) -> Result<Vec<Option<String>>> {
    napi::tokio::task::spawn_blocking(move || {
        let mut dirs = std::fs::read_dir(projects)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let e = e.ok()?;
                e.file_type().ok()?.is_dir().then(|| e.path())
            })
            .collect::<Vec<PathBuf>>();
        // Match libuv's scandir order when multiple projects have the same id.
        dirs.sort_unstable();
        ids.iter()
            .map(|id| {
                dirs.iter()
                    .find_map(|dir| {
                        let mut file = fs::File::open(dir.join(format!("{id}.jsonl"))).ok()?;
                        let size = file.metadata().ok()?.len();
                        let start = size.saturating_sub(TAIL);
                        file.seek(SeekFrom::Start(start)).ok()?;
                        let mut buf = vec![0; (size - start) as usize];
                        file.read_exact(&mut buf).ok()?;
                        Some(last_model(&String::from_utf8_lossy(&buf)))
                    })
                    .flatten()
            })
            .collect()
    })
    .await
    .map_err(|e| napi::Error::from_reason(e.to_string()))
}
fn eligible<'a>(p: L<'a>, record: L<'a>) -> Result<bool> {
    if record.get(c"reportedModel")?.truthy()? {
        return Ok(false);
    }
    let cli = record.get(c"cli")?;
    if cli.truthy()? && !call(cap(p)?, c"isResidentSession", &[cli, record])?.truthy()? {
        return Ok(false);
    }
    Ok(record.get(c"cliSessionId")?.truthy()?
        && !call(opts(p)?, c"effectiveSessionModel", &[record])?.truthy()?)
}
fn finish(p: L<'_>, count: u32) -> Result<L<'_>> {
    if count > 0 {
        call(
            opts(p)?,
            c"saveBestEffort",
            &[text(p, "startup.reported-model-backfill")?],
        )?;
        let logger = p.get(c"log")?;
        if callable(logger)? {
            logger.call_plain(&[text(p,&format!("[multicc] Backfilled reportedModel for {count} session(s) from CLI transcripts"))?])?;
        }
    }
    num(p, count.into())
}
fn projects(p: L<'_>) -> Result<L<'_>> {
    path(p, &[homedir(p)?, text(p, ".claude")?, text(p, "projects")?])
}
fn backfill(p: L<'_>) -> Result<L<'_>> {
    let dir = projects(p)?;
    let fs = p.get(c"fs")?;
    let Some(dirs) = p.catch(|| {
        call(
            fs,
            c"readdirSync",
            &[dir, fields(p, &[("withFileTypes", flag(p, true)?)])?],
        )
    })?
    else {
        return num(p, 0.);
    };
    let records = list(call(opts(p)?.get(c"records")?, c"values", &[])?)?;
    let mut changed = 0;
    for i in 0..length(records)? {
        let record = records.element(i)?;
        if !eligible(p, record)? {
            continue;
        }
        for j in 0..length(dirs)? {
            let entry = dirs.element(j)?;
            if !call(entry, c"isDirectory", &[])?.truthy()? {
                continue;
            }
            let name = cat(p, &[record.get(c"cliSessionId")?, text(p, ".jsonl")?])?;
            let file = path(p, &[dir, entry.get(c"name")?, name])?;
            if let Some(tail) =
                p.catch(|| call(root(p)?, c"readTail", &[fs, file, num(p, TAIL as f64)?]))?
            {
                if let Some(m) = last_model(&s(tail)?) {
                    record.assign(c"reportedModel", text(p, &m)?)?;
                    changed += 1
                }
                break;
            }
        }
    }
    finish(p, changed)
}
fn backfill_async(p: L<'_>) -> Result<L<'_>> {
    let records = opts(p)?.get(c"records")?;
    let items = list(call(records, c"entries", &[])?)?;
    let targets = array(p)?;
    let ids = array(p)?;
    for i in 0..length(items)? {
        let entry = items.element(i)?;
        let rec = entry.element(1)?;
        if eligible(p, rec)? {
            let id = rec.get(c"cliSessionId")?;
            push(ids, string(id)?)?;
            push(
                targets,
                array_of(p, &[entry.element(0)?, rec, id, rec.get(c"cli")?])?,
            )?;
        }
    }
    let work = call(native(p)?, c"reportedModelTails", &[projects(p)?, ids])?;
    then(
        work,
        fields(
            p,
            &[("policy", p), ("records", records), ("targets", targets)],
        )?,
        |s, a| {
            let p = s.get(c"policy")?;
            let records = s.get(c"records")?;
            let targets = s.get(c"targets")?;
            let mut count = 0;
            for i in 0..length(targets)? {
                let m = a[0].element(i)?;
                if !m.truthy()? {
                    continue;
                }
                let t = targets.element(i)?;
                let rec = t.element(1)?;
                if get(records, t.element(0)?)?.equals(rec)?
                    && rec.get(c"cliSessionId")?.equals(t.element(2)?)?
                    && rec.get(c"cli")?.equals(t.element(3)?)?
                    && eligible(p, rec)?
                {
                    rec.assign(c"reportedModel", m)?;
                    count += 1;
                }
            }
            finish(p, count)
        },
    )
}
pub(super) fn create<'a>(ports: L<'a>, options: L<'a>) -> Result<L<'a>> {
    if !object(options)? {
        return Err(ports.type_error("[reported-model] options are required"));
    }
    let records = options.get(c"records")?;
    if !callable(records.optional(c"get")?)? || !callable(records.optional(c"values")?)? {
        return Err(ports.type_error("[reported-model] records map is required"));
    }
    assert_methods(
        options,
        "reported-model",
        &[
            (c"effectiveSessionModel", "effectiveSessionModel"),
            (c"rememberActiveCliState", "rememberActiveCliState"),
            (c"saveBestEffort", "saveBestEffort"),
        ],
    )?;
    let p = state(ports, options, "reported-model")?;
    let logger = options.get(c"log")?;
    if logger.truthy()? && !callable(logger)? {
        return Err(p.type_error("[reported-model] log must be a function"));
    }
    p.set(c"log", logger)?;
    freeze(methods(
        p,
        &[
            ("note", 2, |p, a| {
                let m = a[1];
                if !is_string(m)? || !m.truthy()? || s(m)?.contains("<synthetic>") {
                    return flag(p, false);
                }
                let o = opts(p)?;
                let record = get(o.get(c"records")?, a[0])?;
                if !record.truthy()? || record.get(c"reportedModel")?.equals(m)? {
                    return flag(p, false);
                }
                record.assign(c"reportedModel", m)?;
                call(o, c"rememberActiveCliState", &[record])?;
                call(o, c"saveBestEffort", &[text(p, "runtime.reported-model")?])?;
                flag(p, true)
            }),
            ("backfill", 0, |p, _| backfill(p)),
            ("backfillAsync", 0, |p, _| {
                async_result(p, || backfill_async(p))
            }),
        ],
    )?)
}
