//! File and process work runs on the N-API worker pool.
use super::*;
use napi::{
    bindgen_prelude::{AsyncTask, Buffer, JsValue as _, ToNapiValue},
    ScopedTask,
};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};
pub(super) enum Work {
    Remote(Option<String>),
    Docs(Option<String>),
    Read(String),
    Write(PathBuf, Vec<u8>),
    Remove(String),
    Memory(String, Vec<(String, Vec<u8>)>),
}
pub struct Job(Work);
pub enum Output {
    Json(serde_json::Value),
    Bytes(Vec<u8>),
}
fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|e| napi::Error::from_reason(e.to_string()))
}
fn fs_failure(error: std::io::Error, syscall: &str, path: Option<&Path>) -> napi::Error {
    napi::Error::from_reason(crate::node_fs_error::message(&error, syscall, path, None))
}
fn write_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = fs::File::create(path).map_err(|e| fs_failure(e, "open", Some(path)))?;
    file.write_all(bytes)
        .map_err(|e| fs_failure(e, "write", None))
}
impl<'task> ScopedTask<'task> for Job {
    type Output = Output;
    type JsValue = Unknown<'task>;
    fn compute(&mut self) -> Result<Output> {
        use serde_json::{json, Value};
        Ok(match &self.0 {
            Work::Remote(path) => {
                let result = path
                    .as_ref()
                    .and_then(|p| {
                        std::process::Command::new("git")
                            .args(["remote", "get-url", "origin"])
                            .current_dir(p)
                            .output()
                            .ok()
                    })
                    .filter(|o| o.status.success())
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
                    .filter(|s| !s.is_empty());
                Output::Json(json!(result))
            }
            Work::Docs(root) => {
                let mut docs = serde_json::Map::new();
                if let Some(root) = root {
                    for name in ["CLAUDE.md", "AGENTS.md"] {
                        let path = PathBuf::from(root).join(name);
                        if let Ok(m) = fs::metadata(&path) {
                            if m.is_file() && m.len() <= 256 * 1024 {
                                if let Ok(bytes) = fs::read(path) {
                                    docs.insert(
                                        name.into(),
                                        json!(String::from_utf8_lossy(&bytes)),
                                    );
                                }
                            }
                        }
                    }
                }
                Output::Json(Value::Object(docs))
            }
            Work::Read(path) => Output::Bytes(io(fs::read(path))?),
            Work::Write(path, data) => {
                write_file(path, data)?;
                Output::Json(Value::Null)
            }
            Work::Remove(path) => {
                if let Err(e) = fs::remove_file(path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        return Err(napi::Error::from_reason(e.to_string()));
                    }
                }
                Output::Json(Value::Null)
            }
            Work::Memory(root, entries) => {
                let root = Path::new(root);
                fs::create_dir_all(root).map_err(|e| fs_failure(e, "mkdir", Some(root)))?;
                for (name, bytes) in entries {
                    write_file(&root.join(name), bytes)?;
                }
                Output::Json(json!(entries.len()))
            }
        })
    }
    fn resolve(&mut self, env: &'task Env, output: Output) -> Result<Self::JsValue> {
        let raw = match output {
            Output::Json(v) => unsafe {
                crate::js_bridge::write_value(env.raw(), &multicc_core::js::from_serde(&v))?
            },
            Output::Bytes(v) => unsafe {
                <Buffer as ToNapiValue>::to_napi_value(env.raw(), Buffer::from(v))?
            },
        };
        Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
    }
}
pub(super) fn run(p: L<'_>, work: Work) -> Result<L<'_>> {
    let task = AsyncTask::new(Job(work));
    let raw = unsafe { <AsyncTask<Job> as ToNapiValue>::to_napi_value(p.env(), task)? };
    Ok(L::from_raw(p.env(), raw))
}
pub(super) fn remote<'a>(p: L<'a>, path: L<'a>) -> Result<L<'a>> {
    run(
        p,
        Work::Remote(if path.truthy()? { Some(s(path)?) } else { None }),
    )
}
pub(super) fn temp<'a>(p: L<'a>, prefix: &str, id: L<'a>) -> Result<L<'a>> {
    call(
        ports(p)?.get(c"path")?,
        c"join",
        &[
            call(ports(p)?.get(c"os")?, c"tmpdir", &[])?,
            cat(
                p,
                &[
                    text(p, prefix)?,
                    id,
                    text(p, "-")?,
                    date_now(p)?,
                    text(p, ".bundle")?,
                ],
            )?,
        ],
    )
}
pub(super) fn bytes(v: L<'_>) -> Result<Vec<u8>> {
    let mut data = std::ptr::null_mut();
    let mut len = 0;
    napi::check_status!(unsafe {
        sys::napi_get_buffer_info(v.env(), v.raw(), &mut data, &mut len)
    })?;
    Ok(if len == 0 {
        vec![]
    } else {
        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), len) }.to_vec()
    })
}
pub(super) fn memory<'a>(p: L<'a>, root: L<'a>, entries: Vec<(String, Vec<u8>)>) -> Result<L<'a>> {
    run(p, Work::Memory(s(root)?, entries))
}
