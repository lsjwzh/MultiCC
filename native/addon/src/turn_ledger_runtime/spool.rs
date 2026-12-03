//! N-API adapter for the shared terminal spool cursor.
use multicc_core::turn_hook::spool::{self, SpoolCursor};
use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;

pub(super) use spool::{mkdir, session_id, write};

fn read_page(cursor: &SpoolCursor) -> Result<String> {
    let page = cursor
        .page()
        .map_err(|error| napi::Error::from_reason(error.to_string()))?;
    serde_json::to_string(&page).map_err(|error| napi::Error::from_reason(error.to_string()))
}

#[napi]
pub struct TurnSpoolCursor {
    inner: SpoolCursor,
}

#[napi]
impl TurnSpoolCursor {
    #[napi]
    pub fn next_page(&self) -> AsyncTask<TurnSpoolPage> {
        AsyncTask::new(TurnSpoolPage(self.inner.clone()))
    }
    #[napi]
    pub fn next_sync(&self) -> Result<String> {
        read_page(&self.inner)
    }
    #[napi]
    pub fn begin_delivery(&self) {
        self.inner.begin_delivery();
    }
    #[napi]
    pub fn end_delivery(&self) {
        self.inner.end_delivery();
    }
    #[napi]
    pub fn applied(&self) -> Result<()> {
        self.inner
            .applied()
            .map_err(|error| napi::Error::from_reason(error.to_string()))
    }
    #[napi]
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}

pub struct TurnSpoolPage(SpoolCursor);
impl Task for TurnSpoolPage {
    type Output = String;
    type JsValue = String;
    fn compute(&mut self) -> Result<String> {
        read_page(&self.0)
    }
    fn resolve(&mut self, _: Env, value: String) -> Result<String> {
        Ok(value)
    }
}

#[napi]
pub fn open_turn_spool(dir: String) -> TurnSpoolCursor {
    TurnSpoolCursor {
        inner: spool::open(dir.into()),
    }
}
