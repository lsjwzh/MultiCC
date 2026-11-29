//! File reads run on the libuv worker pool, never on the JavaScript event loop.
use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
};
pub struct Tail {
    path: String,
    bytes: f64,
}
impl Task for Tail {
    type Output = String;
    type JsValue = String;
    fn compute(&mut self) -> Result<String> {
        let stat = match fs::metadata(&self.path) {
            Ok(v) => v,
            Err(_) => return Ok(String::new()),
        };
        let size = (stat.len() as f64).min(self.bytes) as usize;
        let read = || -> std::io::Result<String> {
            let mut file = fs::File::open(&self.path)?;
            file.seek(SeekFrom::Start(stat.len() - size as u64))?;
            let mut bytes = vec![0; size];
            // Buffer.alloc + readSync left trailing zeroes after a short read.
            let _ = file.read(&mut bytes)?;
            let value = String::from_utf8_lossy(&bytes).into_owned();
            Ok(if stat.len() as f64 <= self.bytes {
                value
            } else {
                value[value.find('\n').map_or(0, |n| n + 1)..].to_owned()
            })
        };
        read().map_err(|e| napi::Error::from_reason(e.to_string()))
    }
    fn resolve(&mut self, _: Env, result: String) -> Result<String> {
        Ok(result)
    }
}
#[napi]
pub fn signal_log_tail(path: String, bytes: f64) -> AsyncTask<Tail> {
    AsyncTask::new(Tail { path, bytes })
}
