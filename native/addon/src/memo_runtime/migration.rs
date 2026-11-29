use super::*;
use std::ffi::CStr;

pub(super) fn git_port<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let exec = or(default_object(a[0])?.get(c"run")?, p.get(c"gitLsFiles")?)?;
    let check = function(exec, "isTracked", 2, 2, |exec, args| {
        let work = async_result(exec, || exec.call_plain(args))?;
        let classify = function(exec, "classify", 1, 1, |p, a| {
            let res = a[0];
            let state = if !res.truthy()? {
                "unknown"
            } else if !res.get(c"error")?.truthy()? {
                let out = string(fallback(res.get(c"stdout")?, "".into())?)?;
                if call(out, c"trim", &[])?.truthy()? {
                    "tracked"
                } else {
                    "untracked"
                }
            } else if fold_string(fallback(res.get(c"stderr")?, "".into())?)?
                .to_ascii_lowercase()
                .contains("not a git repository")
            {
                "untracked"
            } else {
                "unknown"
            };
            text(p, state)
        })?;
        call(
            work,
            c"then",
            &[
                classify,
                function(text(exec, "unknown")?, "unknown", 0, 0, constant)?,
            ],
        )
    })?;
    fields(p, &[("isTracked", check)])?.freeze()
}

fn increment(report: L<'_>, key: &CStr) -> Result<()> {
    report.set(key, num(report, report.get(key)?.number()? + 1.)?)
}
fn notify(p: L<'_>, msg: String) -> Result<()> {
    p.get(c"log")?.call_plain(&[text(p, &msg)?])?;
    Ok(())
}

fn record_error<'a>(p: L<'a>, entry: L<'a>, err: L<'a>) -> Result<()> {
    let msg = err.optional(c"message")?;
    let msg = if msg.truthy()? { msg } else { string(err)? };
    let value = fields(
        p,
        &[
            ("id", entry.get(c"id")?),
            ("legacy", entry.get(c"legacy")?),
            ("error", msg),
        ],
    )?;
    push(p.get(c"report")?.get(c"failed")?, value)?;
    notify(
        p,
        format!(
            "[memo] migration failed for {}: {}",
            s(entry.get(c"legacy")?)?,
            s(msg)?
        ),
    )
}

fn copy_memo<'a>(p: L<'a>, dir: L<'a>) -> Result<()> {
    let dir_path = dir.optional(c"path")?;
    let id = dir.optional(c"id")?;
    if !dir_path.truthy()? || !id.truthy()? {
        return Ok(());
    }
    let path = p.get(c"path")?;
    let legacy = call(
        path,
        c"join",
        &[dir_path, text(p, LEGACY_PROJECT_MEMO_FILENAME)?],
    )?;
    let files = p.get(c"files")?;
    if !p
        .catch(|| call(files, c"exists", &[legacy]))?
        .map(|v| v.truthy())
        .transpose()?
        .unwrap_or(false)
    {
        return Ok(());
    }
    let entry = fields(p, &[("id", id), ("dirPath", dir_path), ("legacy", legacy)])?;
    let report = p.get(c"report")?;
    increment(report, c"found")?;
    let result = (|| {
        let legacy_version = file_version(files, legacy, true)?;
        let legacy_text = call(files, c"readText", &[legacy])?;
        let dir = call(path, c"join", &[p.get(c"root")?, string(id)?])?;
        let target = call(path, c"join", &[dir, text(p, MEMO_FILENAME)?])?;
        entry.set(c"target", target)?;
        if call(files, c"exists", &[target])?.truthy()? {
            if !call(files, c"readText", &[target])?.equals(legacy_text)? {
                return conflict(p, entry);
            }
            increment(report, c"alreadyStored")?;
        } else {
            call(files, c"ensureDir", &[dir])?;
            call(files, c"writeAtomic", &[target, legacy_text])?;
            increment(report, c"moved")?;
        }
        entry.set(c"legacyVersion", legacy_version)?;
        entry.set(c"targetVersion", file_version(files, target, false)?)?;
        if legacy_version.nullish()? {
            // Lightweight injected ports may only report the destination mtime.
            entry.set(c"copiedText", legacy_text)?;
        }
        push(p.get(c"pending")?, entry)
    })();
    if let Err(error) = result {
        record_error(p, entry, caught_value(p, error)?)?;
    }
    Ok(())
}

fn conflict(p: L<'_>, entry: L<'_>) -> Result<()> {
    push(
        p.get(c"report")?.get(c"conflicts")?,
        pick(entry, &[c"id", c"legacy", c"target"])?,
    )?;
    notify(
        p,
        format!(
            "[memo] conflict: {} differs from {}; legacy file kept, reconcile manually",
            s(entry.get(c"legacy")?)?,
            s(entry.get(c"target")?)?
        ),
    )
}

// Real filesystem ports expose inode, size and change times. A lightweight
// destination port may instead use its modification time as its version.
fn file_version<'a>(files: L<'a>, path: L<'a>, require_identity: bool) -> Result<L<'a>> {
    let snapshot = files.catch(|| {
        let stat = call(files, c"stat", &[path])?;
        let mtime = stat.get(c"mtimeMs")?;
        if !finite(mtime)? {
            return null(files);
        }
        let version = array_of(files, &[mtime])?;
        for key in [c"dev", c"ino", c"size", c"ctimeMs"] {
            let field = stat.get(key)?;
            if require_identity && !finite(field)? {
                return null(files);
            }
            push(version, field)?;
        }
        stringify(version)
    })?;
    match snapshot {
        Some(version) => Ok(version),
        None => null(files),
    }
}

fn complete<'a>(p: L<'a>, entry: L<'a>, tracked: L<'a>) -> Result<L<'a>> {
    let report = p.get(c"report")?;
    let legacy = entry.get(c"legacy")?;
    if tracked.is_string("untracked")? {
        let files = p.get(c"files")?;
        // The Git query yields. A second migration can finish, or an editor
        // can change either memo, before it is safe to remove the old copy.
        if !call(files, c"exists", &[legacy])?.truthy()? {
            return undef(p);
        }
        let target = entry.get(c"target")?;
        let source_at_copy = entry.get(c"legacyVersion")?;
        let target_at_copy = entry.get(c"targetVersion")?;
        let same_source = if source_at_copy.nullish()? {
            call(files, c"readText", &[legacy])?.equals(entry.get(c"copiedText")?)?
        } else {
            source_at_copy.equals(file_version(files, legacy, true)?)?
        };
        // A successful write already established the contents. If either file
        // was replaced during the Git lookup, keep the legacy copy.
        if !same_source
            || target_at_copy.nullish()?
            || !target_at_copy.equals(file_version(files, target, false)?)?
        {
            conflict(p, entry)?;
            return undef(p);
        }
        call(files, c"remove", &[legacy])?;
        increment(report, c"removed")?;
    } else {
        push(
            report.get(c"keptTracked")?,
            fields(
                p,
                &[
                    ("id", entry.get(c"id")?),
                    ("legacy", legacy),
                    ("tracked", tracked),
                ],
            )?,
        )?;
        notify(
            p,
            format!(
                "[memo] {} is {} in git; content copied to {}, legacy file left in place",
                s(legacy)?,
                s(tracked)?,
                s(entry.get(c"target")?)?
            ),
        )?;
    }
    undef(p)
}

fn next<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let pending = p.get(c"pending")?;
    let i = p.get(c"index")?.number()? as u32;
    if i >= length(pending)? {
        let r = p.get(c"report")?;
        if r.get(c"found")?.truthy()? {
            notify(p, format!("[memo] legacy project memos: {} found, {} copied to the memory store, {} already stored, {} removed from project trees, {} kept (git-tracked), {} conflicts, {} failed",
                s(r.get(c"found")?)?, s(r.get(c"moved")?)?, s(r.get(c"alreadyStored")?)?, s(r.get(c"removed")?)?,
                length(r.get(c"keptTracked")?)?, length(r.get(c"conflicts")?)?, length(r.get(c"failed")?)?))?;
        }
        return Ok(r);
    }
    let entry = pending.element(i)?;
    p.set(c"index", num(p, (i + 1).into())?)?;
    let s = fields(p, &[("job", p), ("entry", entry)])?;
    let check = async_result(p, || {
        call(
            p.get(c"git")?,
            c"isTracked",
            &[
                entry.get(c"dirPath")?,
                text(p, LEGACY_PROJECT_MEMO_FILENAME)?,
            ],
        )
    })?;
    let result = then(check, s, |s, a| {
        complete(s.get(c"job")?, s.get(c"entry")?, a[0])
    })?;
    let handled = recover(result, s, |s, a| {
        record_error(s.get(c"job")?, s.get(c"entry")?, a[0])?;
        undef(s)
    })?;
    then(handled, p, next)
}

pub(super) fn start<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let report = fields(p, &[])?;
    for name in [c"found", c"moved", c"alreadyStored", c"removed"] {
        report.set(name, num(p, 0.)?)?;
    }
    for name in [c"keptTracked", c"conflicts", c"failed"] {
        report.set(name, array(p)?)?;
    }
    let files = opts.get(c"files")?;
    let root = opts.get(c"memoRoot")?;
    let done = if files.truthy()? && root.truthy()? {
        let git = opts.get(c"git")?;
        let state = fields(
            p,
            &[
                ("files", files),
                ("root", root),
                ("report", report),
                ("pending", array(p)?),
                ("index", num(p, 0.)?),
                (
                    "path",
                    with_default(opts.get(c"pathPort")?, p.get(c"path")?)?,
                ),
                (
                    "log",
                    with_default(
                        opts.get(c"log")?,
                        function(p, "noop", 0, 0, |p, _| undef(p))?,
                    )?,
                ),
                (
                    "git",
                    if git.undefined()? {
                        git_port(p, &mut [undef(p)?])?
                    } else {
                        git
                    },
                ),
            ],
        )?;
        with_default(opts.get(c"directories")?, array(p)?)?
            .for_each(|dir| copy_memo(state, dir))?;
        async_result(p, || next(state, &mut []))?
    } else {
        resolved(report)?
    };
    fields(p, &[("report", report), ("done", done)])
}
