use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;

#[napi]
pub fn log_housekeeping_options(retain: f64, tail: f64) -> Vec<f64> {
    let (retain, tail) = multicc_core::log_housekeeping::options(retain, tail);
    vec![retain, tail]
}

pub struct Sweep {
    dir: String,
    retain: f64,
    tail: f64,
    at: f64,
    active: Vec<String>,
}
impl Task for Sweep {
    type Output = String;
    type JsValue = String;
    fn compute(&mut self) -> Result<String> {
        Ok(multicc_core::log_housekeeping::sweep(
            &self.dir,
            self.retain,
            self.tail,
            self.at,
            &self.active,
        )
        .to_string())
    }
    fn resolve(&mut self, _: Env, output: String) -> Result<String> {
        Ok(output)
    }
}

#[napi]
pub fn log_housekeeping_sweep(
    dir: String,
    retain: f64,
    tail: f64,
    at: f64,
    active: Vec<String>,
) -> AsyncTask<Sweep> {
    AsyncTask::new(Sweep {
        dir,
        retain,
        tail,
        at,
        active,
    })
}
