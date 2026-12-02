//! Bounded host IO jobs leave the JavaScript thread before touching disk/process tables.
use crate::host_api::*;
use napi::{
    bindgen_prelude::{AsyncTask, JsValue as _, ToNapiValue},
    ScopedTask,
};
pub(crate) struct Job(Option<Box<dyn FnOnce() -> Result<serde_json::Value> + Send>>);
impl<'task> ScopedTask<'task> for Job {
    type Output = serde_json::Value;
    type JsValue = Unknown<'task>;
    fn compute(&mut self) -> Result<Self::Output> {
        self.0.take().expect("job runs once")()
    }
    fn resolve(&mut self, env: &'task Env, output: Self::Output) -> Result<Self::JsValue> {
        let raw = unsafe {
            crate::js_bridge::write_value(env.raw(), &multicc_core::js::from_serde(&output))?
        };
        Ok(unsafe { Unknown::from_raw_unchecked(env.raw(), raw) })
    }
}
pub(crate) fn run(
    p: L<'_>,
    work: impl FnOnce() -> Result<serde_json::Value> + Send + 'static,
) -> Result<L<'_>> {
    let raw = unsafe {
        <AsyncTask<Job> as ToNapiValue>::to_napi_value(
            p.env(),
            AsyncTask::new(Job(Some(Box::new(work)))),
        )?
    };
    Ok(L::from_raw(p.env(), raw))
}
pub(crate) fn data(p: L<'_>) -> Result<serde_json::Value> {
    let encoded = json_call(p, c"stringify", p)?;
    if encoded.undefined()? {
        return Ok(serde_json::Value::Null);
    }
    serde_json::from_str(&fold_string(encoded)?)
        .map_err(|e| napi::Error::from_reason(e.to_string()))
}
