//! Synchronous JS event capture with ordered worker-thread writes per session.
use crate::host_api::*;
use napi::{bindgen_prelude::AsyncTask, Task};
use napi_derive::napi;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub struct Append {
    file: String,
    line: String,
    estimate: f64,
    limit: f64,
    keep: f64,
}
impl Append {
    fn write(&self) -> io::Result<()> {
        let open = || {
            fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(&self.file)
        };
        let mut handle = match open() {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if let Some(parent) = Path::new(&self.file).parent() {
                    fs::create_dir_all(parent)?;
                }
                open()?
            }
            result => result?,
        };
        handle.write_all(self.line.as_bytes())
    }
}
impl Task for Append {
    type Output = Vec<f64>;
    type JsValue = Vec<f64>;
    fn compute(&mut self) -> Result<Vec<f64>> {
        let dropped = if self.write().is_ok() { 0. } else { 1. };
        let mut estimate = self.estimate;
        if estimate >= self.limit {
            estimate = fs::metadata(&self.file).map_or(0., |m| m.len() as f64);
            if estimate >= self.limit {
                let mut generation = self.keep - 1.;
                while generation.is_finite() && generation >= 1. {
                    let _ = fs::rename(
                        format!("{}.{generation}", self.file),
                        format!("{}.{}", self.file, generation + 1.),
                    );
                    generation -= 1.;
                }
                let _ = fs::rename(&self.file, format!("{}.1", self.file));
                estimate = 0.;
            }
        }
        Ok(vec![estimate, dropped])
    }
    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

#[napi]
pub fn append_turn_journal(
    file: String,
    mut line: String,
    estimate: f64,
    limit: f64,
    keep: f64,
) -> AsyncTask<Append> {
    line.push('\n');
    AsyncTask::new(Append {
        file,
        line,
        estimate,
        limit,
        keep,
    })
}

fn state<'a>(s: L<'a>, id: L<'a>) -> Result<L<'a>> {
    let sessions = s.get(c"sessions")?;
    let existing = call(sessions, c"get", &[id])?;
    if !existing.undefined()? {
        return Ok(existing);
    }
    let row = fields(
        s,
        &[
            ("seq", num(s, 0.)?),
            ("bytes", num(s, 0.)?),
            ("queue", resolved(undef(s)?)?),
        ],
    )?;
    call(sessions, c"set", &[id, row])?;
    Ok(row)
}
fn file<'a>(s: L<'a>, id: L<'a>, suffix: &str) -> Result<L<'a>> {
    let stem = call(
        s.get(c"native")?,
        c"journalFileStem",
        &[string(fallback(id, V::from(""))?)?, flag(s, true)?],
    )?;
    let name = call(
        stem,
        c"concat",
        &[text(s, ".events.jsonl")?, text(s, suffix)?],
    )?;
    call(
        s.get(c"path")?,
        c"join",
        &[s.get(c"dir")?.call_plain(&[])?, name],
    )
}
fn increment(s: L<'_>, key: &std::ffi::CStr, n: f64) -> Result<()> {
    s.set(key, num(s, s.get(key)?.number()? + n)?)
}
fn note<'a>(s: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !callable(s.get(c"dir")?)? || !object(a[1])? {
        return undef(s);
    }
    let kind = a[1].get(c"type")?;
    let skip = s.get(c"skip")?;
    if if callable(skip)? {
        skip.call_plain(&[kind])?.truthy()?
    } else {
        kind.is_string("part_delta")?
    } {
        return undef(s);
    }
    let row = state(s, a[0])?;
    increment(row, c"seq", 1.)?;
    let line = call(
        s.get(c"native")?,
        c"journalEventLine",
        &[row.get(c"seq")?, a[1], s.get(c"now")?],
    )?;
    if line.nullish()? {
        return undef(s);
    }
    let op = fields(s, &[("s", s), ("row", row), ("id", a[0]), ("line", line)])?;
    let write = function(op, "append", 0, 0, |op, _| {
        let s = op.get(c"s")?;
        let row = op.get(c"row")?;
        let line = op.get(c"line")?;
        let bytes = row.get(c"bytes")?.number()? + line.get(c"length")?.number()? + 1.;
        let pending = call(
            s.get(c"native")?,
            c"appendTurnJournal",
            &[
                file(s, op.get(c"id")?, "")?,
                line,
                num(s, bytes)?,
                s.get(c"limit")?,
                s.get(c"keep")?,
            ],
        )?;
        then(pending, op, |op, a| {
            op.get(c"row")?.set(c"bytes", a[0].element(0)?)?;
            increment(op.get(c"s")?, c"dropped", a[0].element(1)?.number()?)?;
            undef(op)
        })
    })?;
    let queue = call(row.get(c"queue")?, c"then", &[write, write])?;
    row.set(
        c"queue",
        recover(queue, s, |s, _| {
            increment(s, c"dropped", 1.)?;
            undef(s)
        })?,
    )?;
    undef(s)
}

fn read<'a>(s: L<'a>, id: L<'a>, all: bool) -> Result<L<'a>> {
    let out = array(s)?;
    if !callable(s.get(c"dir")?)? {
        return Ok(out);
    }
    let mut generation = if all { s.get(c"keep")?.number()? } else { 0. };
    loop {
        let numbered = generation.is_finite() && generation >= 1.;
        let suffix = if numbered {
            format!(".{generation}")
        } else {
            String::new()
        };
        if let Some(raw) = s.catch(|| {
            call(
                s.get(c"fs")?,
                c"readFileSync",
                &[file(s, id, &suffix)?, text(s, "utf8")?],
            )
        })? {
            let decoded = call(s.get(c"native")?, c"journalDecode", &[raw, flag(s, false)?])?;
            increment(s, c"corruptLines", decoded.get(c"corrupt")?.number()?)?;
            decoded.get(c"rows")?.for_each(|r| {
                call(out, c"push", &[r])?;
                Ok(())
            })?;
        }
        if !numbered {
            break;
        }
        generation -= 1.;
    }
    Ok(out)
}

fn create<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = default_object(a[0])?;
    let positive = |key, default| -> Result<L<'a>> {
        let v = d.get(key)?.number()?;
        num(p, if v > 0. { v } else { default })
    };
    let clock = d.get(c"now")?;
    let s = fields(
        p,
        &[
            ("native", p.get(c"native")?),
            ("path", p.get(c"path")?),
            ("fs", p.get(c"fs")?),
            ("sessions", p.global()?.get(c"Map")?.construct(&[])?),
            ("dropped", num(p, 0.)?),
            ("corruptLines", num(p, 0.)?),
            ("dir", d.get(c"dir")?),
            ("skip", d.get(c"skip")?),
            ("limit", positive(c"maxFileBytes", 2097152.)?),
            ("keep", positive(c"keep", 2.)?),
            (
                "now",
                if callable(clock)? {
                    clock
                } else {
                    p.global()?.get(c"Date")?.get(c"now")?
                },
            ),
        ],
    )?;
    methods(
        s,
        &[
            ("note", 2, note),
            ("read", 1, |s, a| read(s, a[0], false)),
            ("readAll", 1, |s, a| read(s, a[0], true)),
            ("stats", 0, |s, _| {
                fields(
                    s,
                    &[
                        ("sessions", s.get(c"sessions")?.get(c"size")?),
                        ("dropped", s.get(c"dropped")?),
                        ("corruptLines", s.get(c"corruptLines")?),
                    ],
                )
            }),
            ("whenIdle", 1, |s, a| {
                if callable(s.get(c"dir")?)? {
                    state(s, a[0])?.get(c"queue")
                } else {
                    resolved(undef(s)?)
                }
            }),
        ],
    )?
    .freeze()
}
#[napi]
pub fn turn_event_journal_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(defaulted_methods(p, &[("createTurnEventJournal", 0, 1, create)])?.raw())
}
