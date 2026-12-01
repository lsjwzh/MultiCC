//! Escalate a stopped writer's owned process tree, rechecking process identity
//! between TERM and KILL. Node provides the OS snapshot, signal and timer ports.
use crate::event_push_ports::util::*;
use napi_derive::napi;

fn find<'a>(snapshot: L<'a>, pid: L<'a>) -> Result<L<'a>> {
    let mut found = undef(snapshot)?;
    snapshot.for_each_while(|rec| {
        if rec.get(c"pid")?.equals(pid)? {
            found = rec;
            Ok(false)
        } else {
            Ok(true)
        }
    })?;
    Ok(found)
}
fn finish<'a>(f: L<'a>, code: &str, killed: u32, survivors: L<'a>) -> Result<L<'a>> {
    let pids = array(f)?;
    survivors.for_each(|r| push(pids, r.get(c"pid")?))?;
    let ok = length(pids)? == 0;
    let status = if ok {
        code.to_owned()
    } else {
        format!("{code}_survived")
    };
    fields(
        f,
        &[
            ("ok", flag(f, ok)?),
            ("code", text(f, &status)?),
            ("killed", num(f, killed as f64)?),
            ("survivors", pids),
        ],
    )
}
fn signal<'a>(f: L<'a>, records: L<'a>, name: &str) -> Result<()> {
    let send = f.get(c"signal")?;
    records.for_each(|rec| {
        send.call_plain(&[rec, text(f, name)?])?;
        Ok(())
    })
}
fn deadline<'a>(state: L<'a>, grace: L<'a>) -> Result<L<'a>> {
    state.get(c"add")?.call_plain(&[date_now(state)?, grace])
}
fn poll(state: L<'_>) -> Result<L<'_>> {
    let f = state.get(c"owner")?;
    let snapshot = f.get(c"table")?.call_plain(&[])?;
    then(snapshot, state, |state, a| poll_snapshot(state, a[0]))
}
fn poll_snapshot<'a>(state: L<'a>, snapshot: L<'a>) -> Result<L<'a>> {
    let f = state.get(c"owner")?;
    let alive = array(f)?;
    state.get(c"watched")?.for_each(|rec| {
        let current = find(snapshot, rec.get(c"pid")?)?;
        if f.get(c"sameProcess")?
            .call_plain(&[rec, current])?
            .truthy()?
        {
            push(alive, rec)?
        }
        Ok(())
    })?;
    if length(alive)? > 0 && date_now(f)?.number()? < state.get(c"deadline")?.explicit_number()? {
        return then(promise_after(f, num(f, 100.)?)?, state, |s, _| poll(s));
    }
    Ok(alive)
}
fn stop<'a>(f: L<'a>, pid: L<'a>, opts: L<'a>, writer: bool) -> Result<L<'a>> {
    let reason = with_default(default_object(opts)?.get(c"reason")?, text(f, "escalated")?)?;
    if !integer(pid)? || pid.number()? <= 1. || pid.equals(f.get(c"pid")?)? {
        return finish(f, "writer_pid_unusable", 0, array(f)?);
    }
    let snapshot = f.get(c"table")?.call_plain(&[])?;
    let frame = fields(
        f,
        &[
            ("owner", f),
            ("pid", pid),
            ("reason", reason),
            ("writer", flag(f, writer)?),
        ],
    )?;
    then(snapshot, frame, |frame, a| {
        stop_snapshot(
            frame.get(c"owner")?,
            frame.get(c"pid")?,
            frame.get(c"reason")?,
            frame.get(c"writer")?.truthy()?,
            a[0],
        )
    })
}
fn stop_snapshot<'a>(
    f: L<'a>,
    pid: L<'a>,
    reason: L<'a>,
    writer: bool,
    snapshot: L<'a>,
) -> Result<L<'a>> {
    let root = find(snapshot, pid)?;
    if !root.truthy()? {
        return finish(f, "writer_already_gone", 0, array(f)?);
    }
    let roots = array_of(f, &[root])?;
    let excluded = f
        .get(c"protectedAncestors")?
        .call_plain(&[snapshot, roots])?;
    call(excluded, c"add", &[f.get(c"pid")?])?;
    let map = f
        .get(c"descendants")?
        .call_plain(&[snapshot, roots, excluded])?;
    let owned = array(f)?;
    list(call(map, c"values", &[])?)?.for_each(|rec| {
        if !rec.get(c"pid")?.equals(pid)? {
            push(owned, rec)?
        }
        Ok(())
    })?;
    call(owned, c"reverse", &[])?;
    if writer {
        push(owned, root)?
    } else if length(owned)? == 0 {
        return finish(f, "writer_has_no_descendants", 0, owned);
    }
    signal(f, owned, "SIGTERM")?;
    let state = fields(
        f,
        &[
            ("owner", f),
            ("pid", pid),
            ("reason", reason),
            ("writer", flag(f, writer)?),
            ("killed", num(f, length(owned)? as f64)?),
            ("watched", owned),
            ("deadline", deadline(f, f.get(c"termGraceMs")?)?),
        ],
    )?;
    then(poll(state)?, state, |st, a| {
        let f = st.get(c"owner")?;
        if length(a[0])? == 0 {
            return result(st, a[0]);
        }
        let name = if st.get(c"writer")?.truthy()? {
            "writer_sigkill"
        } else {
            "writer_descendants_sigkill"
        };
        f.get(c"log")?.call_plain(&[
            text(f, name)?,
            fields(
                f,
                &[
                    ("pid", st.get(c"pid")?),
                    ("count", num(f, length(a[0])? as f64)?),
                    ("reason", st.get(c"reason")?),
                ],
            )?,
        ])?;
        signal(f, a[0], "SIGKILL")?;
        st.set(c"watched", a[0])?;
        st.set(c"deadline", deadline(f, f.get(c"killGraceMs")?)?)?;
        then(poll(st)?, st, |st, a| result(st, a[0]))
    })
}
fn result<'a>(st: L<'a>, live: L<'a>) -> Result<L<'a>> {
    let name = if st.get(c"writer")?.truthy()? {
        "writer_stopped"
    } else if length(live)? == 0 {
        "writer_descendants_stopped"
    } else {
        "writer_descendants"
    };
    finish(st, name, st.get(c"killed")?.number()? as u32, live)
}
#[napi]
pub fn writer_escalation(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(
        p,
        &[
            ("stopDescendants", 1, 2, |f, a| {
                async_result(f, || stop(f, a[0], a[1], false))
            }),
            ("stopWriter", 1, 2, |f, a| {
                async_result(f, || stop(f, a[0], a[1], true))
            }),
        ],
    )?
    .raw())
}
