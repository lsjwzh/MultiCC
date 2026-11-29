use crate::event_push_ports::util::*;
use multicc_core::native_session_probe::{self as core, Disk, Entry, FileSystem, Probe};
use napi_derive::napi;
use std::{io, path::Path};

// Keep the synchronous API for existing callers with injected Node filesystems.
// The production switch uses the async disk implementation below.
struct HostFs<'a>(L<'a>);
impl HostFs<'_> {
    fn operation<T>(&self, f: impl FnOnce() -> Result<T>) -> io::Result<Option<T>> {
        match f() {
            Ok(v) => Ok(Some(v)),
            Err(error) => {
                let missing = self
                    .0
                    .exception_value()
                    .ok()
                    .flatten()
                    .and_then(|e| s(e.get(c"code").ok()?).ok())
                    .is_some_and(|c| matches!(c.as_str(), "ENOENT" | "ENOTDIR"));
                if missing {
                    Ok(None)
                } else {
                    Err(io::Error::other(error.reason))
                }
            }
        }
    }
}
impl FileSystem for HostFs<'_> {
    fn list(&self, dir: &Path) -> io::Result<Option<Vec<Entry>>> {
        let fs = self.0;
        self.operation(|| {
            let items = call(
                fs,
                c"readdirSync",
                &[
                    text(fs, &dir.to_string_lossy())?,
                    fields(fs, &[("withFileTypes", flag(fs, true)?)])?,
                ],
            )?;
            (0..length(items)?)
                .map(|i| {
                    let e = items.element(i)?;
                    Ok(Entry {
                        name: s(e.get(c"name")?)?.into(),
                        directory: call(e, c"isDirectory", &[])?.truthy()?,
                        file: call(e, c"isFile", &[])?.truthy()?,
                        symlink: call(e, c"isSymbolicLink", &[])?.truthy()?,
                    })
                })
                .collect()
        })
    }
    fn exists(&self, file: &Path) -> io::Result<bool> {
        Ok(self
            .operation(|| {
                call(
                    self.0,
                    c"statSync",
                    &[text(self.0, &file.to_string_lossy())?],
                )
            })?
            .is_some())
    }
}
fn parse_probe(input: &str) -> Result<Probe> {
    serde_json::from_str(input).map_err(|e| napi::Error::from_reason(e.to_string()))
}
#[napi]
pub fn native_session_probe_sync(
    input: String,
    env: Env,
    fs: Option<Unknown<'_>>,
) -> Result<Option<bool>> {
    let probe = parse_probe(&input)?;
    Ok(match fs {
        Some(fs) => probe.run(&HostFs(L::new(&env, fs))),
        None => probe.run(&Disk),
    }
    .ok()
    .flatten())
}
#[napi]
pub async fn native_session_probe_async(input: String) -> Result<Option<bool>> {
    let probe = parse_probe(&input)?;
    napi::tokio::task::spawn_blocking(move || probe.run(&Disk).ok().flatten())
        .await
        .map_err(|e| napi::Error::from_reason(e.to_string()))
}
#[napi]
pub fn opencode_session_probe(path: String, id: String) -> Option<bool> {
    core::opencode(Path::new(&path), &id)
}
