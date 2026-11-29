use super::*;

fn remember<'a>(s: L<'a>, key: L<'a>, value: L<'a>, jitter: bool) -> Result<L<'a>> {
    if key.truthy()? {
        let d = s.get(c"deps")?;
        let extra = if jitter {
            (call(d, c"random", &[])?.number()? * s.get(c"jitter")?.number()?).floor()
        } else {
            0.
        };
        let expiry = call(d, c"now", &[])?.number()? + s.get(c"ttl")?.number()? + extra;
        put(
            s.get(c"cache")?,
            key,
            fields(s, &[("value", value), ("expiry", num(s, expiry)?)])?,
        )?;
    }
    Ok(value)
}
pub(super) fn fresh<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let f = fields(s, &[("state", s), ("session", a[1])])?;
    let job = invoke(s.get(c"deps")?, c"gitWorktreeMergeState", &a[..2])?;
    then(job, f, |f, a| {
        remember(
            f.get(c"state")?,
            f.get(c"session")?.optional(c"id")?,
            a[0],
            false,
        )
    })
}
fn run(job: L<'_>) -> Result<L<'_>> {
    let s = job.get(c"state")?;
    let deps = s.get(c"deps")?;
    let key = job.get(c"key")?;
    let current = get(s.get(c"cache")?, key)?;
    if current.truthy()? && current.get(c"expiry")?.number()? > call(deps, c"now", &[])?.number()? {
        return current.get(c"value");
    }
    if !has(deps.get(c"records")?, key)? {
        return if current.truthy()? {
            current.get(c"value")
        } else {
            null(s)
        };
    }
    then(
        call(
            deps,
            c"gitWorktreeMergeState",
            &[job.get(c"dir")?, job.get(c"session")?],
        )?,
        job,
        |job, a| remember(job.get(c"state")?, job.get(c"key")?, a[0], true),
    )
}
fn pump(s: L<'_>) -> Result<()> {
    let queue = s.get(c"queue")?;
    let active = s.get(c"active")?;
    let limit = s.get(c"limit")?.number()?;
    while size(active)? < limit {
        let mut index = None;
        for i in 0..length(queue)? {
            if !has(active, queue.element(i)?.get(c"directory")?)? {
                index = Some(i);
                break;
            }
        }
        let Some(i) = index else { break };
        let job = call(queue, c"splice", &[num(s, i.into())?, num(s, 1.)?])?.element(0)?;
        call(active, c"add", &[job.get(c"directory")?])?;
        let pending = then(undef(s)?, job, |job, _| run(job))?;
        // The cached caller has already received its last known state.
        let settled = recover(pending, job, |j, _| undef(j))?;
        call(
            settled,
            c"finally",
            &[function(job, "releaseRefresh", 0, 0, |job, _| {
                let s = job.get(c"state")?;
                let key = job.get(c"key")?;
                let jobs = s.get(c"pending")?;
                if get(jobs, key)?.equals(job)? {
                    delete(jobs, key)?;
                }
                delete(s.get(c"active")?, job.get(c"directory")?)?;
                pump(s)?;
                undef(s)
            })?],
        )?;
    }
    Ok(())
}
pub(super) fn cached<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let dir = a[0];
    let session = a[1];
    let key = session.optional(c"id")?;
    let loading = root(s)?.get(c"loading")?;
    if !key.truthy()? {
        return Ok(loading);
    }
    let cached = get(s.get(c"cache")?, key)?;
    let jobs = s.get(c"pending")?;
    let queue = s.get(c"queue")?;
    let stale = !cached.truthy()?
        || cached.get(c"expiry")?.number()? <= call(s.get(c"deps")?, c"now", &[])?.number()?;
    if stale && !has(jobs, key)? {
        let directory = or(
            dir.optional(c"id")?,
            or(dir.optional(c"path")?, text(s, "__unknown_directory__")?)?,
        )?;
        let job = fields(
            s,
            &[
                ("state", s),
                ("dir", dir),
                ("session", session),
                ("key", key),
                ("directory", directory),
            ],
        )?;
        put(jobs, key, job)?;
        push(queue, job)?;
        pump(s)?;
    } else if a[2].optional(c"priority")?.truthy()? && has(jobs, key)? {
        for i in 1..length(queue)? {
            if queue.element(i)?.get(c"key")?.equals(key)? {
                let job = call(queue, c"splice", &[num(s, i.into())?, num(s, 1.)?])?.element(0)?;
                call(queue, c"unshift", &[job])?;
                break;
            }
        }
    }
    if cached.truthy()? {
        cached.get(c"value")
    } else {
        Ok(loading)
    }
}
