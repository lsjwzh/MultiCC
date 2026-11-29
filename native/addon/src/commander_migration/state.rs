use super::*;

pub(super) fn create<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let s = fields(
        p,
        &[
            ("phase", text(p, "pending")?),
            ("startedAt", null(p)?),
            ("completedAt", null(p)?),
            ("directories", map(p)?),
        ],
    )?;
    methods(
        s,
        &[
            ("setPhase", 1, set_phase),
            ("setDirectory", 2, set_directory),
            ("statusFor", 1, status),
            ("snapshot", 0, snapshot),
        ],
    )?
    .freeze()
}
fn set_phase<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let phase = a[0];
    s.set(c"phase", phase)?;
    let key = if phase.is_string("running")? {
        Some(c"startedAt")
    } else if phase.is_string("complete")? {
        Some(c"completedAt")
    } else {
        None
    };
    if let Some(k) = key {
        s.set(
            k,
            call(
                s.global()?.get(c"Date")?.construct(&[])?,
                c"toISOString",
                &[],
            )?,
        )?
    }
    undef(s)
}
fn set_directory<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = clean(a[0])?;
    if id.truthy()? {
        let result = fields(s, &[("directoryId", id)])?;
        result.spread_from(a[1])?;
        put(s.get(c"directories")?, id, result.freeze()?)?;
    }
    undef(s)
}
fn status<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let id = clean(a[0])?;
    let phase = s.get(c"phase")?;
    let waiting = phase.is_string("pending")? || phase.is_string("running")?;
    let entry = if waiting {
        undef(s)?
    } else {
        get(s.get(c"directories")?, id)?
    };
    let ready = entry.optional(c"status")?.is_string("ready")?;
    let code = if waiting {
        text(s, "commander_migration_pending")?
    } else if !entry.truthy()? {
        text(s, "commander_migration_required")?
    } else if ready {
        null(s)?
    } else {
        entry.get(c"code")?
    };
    let result = fields(
        s,
        &[
            ("ready", flag(s, ready)?),
            ("phase", phase),
            ("directoryId", or(id, null(s)?)?),
            ("code", code),
        ],
    )?;
    if entry.truthy()? {
        result.set(c"sessionId", or(entry.get(c"sessionId")?, null(s)?)?)?
    }
    Ok(result)
}
fn snapshot<'a>(s: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    let dirs = s.get(c"directories")?;
    let failures = array(s)?;
    let mut ready = 0u32;
    let mut skipped = 0u32;
    call(dirs, c"values", &[])?.for_each(|r| {
        let status = r.get(c"status")?;
        if status.is_string("failed")? {
            push(failures, pick(r, &[c"directoryId", c"code"])?)?;
        } else if status.is_string("ready")? {
            ready += 1;
        } else if status.is_string("skipped")? {
            skipped += 1;
        }
        Ok(())
    })?;
    let phase = s.get(c"phase")?;
    fields(
        s,
        &[
            ("phase", phase),
            (
                "ready",
                flag(s, phase.is_string("complete")? && length(failures)? == 0)?,
            ),
            ("startedAt", s.get(c"startedAt")?),
            ("completedAt", s.get(c"completedAt")?),
            ("directoryCount", dirs.get(c"size")?),
            ("readyCount", num(s, ready.into())?),
            ("skippedCount", num(s, skipped.into())?),
            ("failures", failures),
        ],
    )
}
