//! Batch 20 event/push runtime owners. Importing this API does not open stores.
mod actions;
mod actions_webhook;
mod bark;
mod bark_transport;
mod business;
mod business_receipts;
mod business_request;
mod channels;
mod engine;
mod engine_chains;
mod engine_rules;
mod engine_run;
mod employee_distill;
mod errors;
mod fcm;
mod host;
mod hub;
mod runtime;
mod runtime_classify;
mod runtime_notify;
mod runtime_text;
mod service;
mod service_send;
pub(crate) mod util;

use napi_derive::napi;
use util::*;

#[napi]
pub fn event_push_ports_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let owner = fields(ports, &[("ports", ports)])?;
    ports.set(c"errors", errors::classes(owner)?)?;
    business_request::init(owner)?;
    ports.set(c"classifyPrompt", runtime_text::prompt(owner)?)?;
    let actions = actions::api(owner)?;
    ports.set(c"actions", actions)?;
    Ok(fields(
        owner,
        &[
            ("actions", actions),
            ("engine", engine::api(owner)?),
            ("host", host::api(owner)?),
            ("hub", hub::api(owner)?),
            ("bark", bark::api(owner)?),
            ("business", business::api(owner)?),
            ("channels", channels::api(owner)?),
            ("fcm", fcm::api(owner)?),
            ("runtime", runtime::api(owner)?),
            ("service", service::api(owner)?),
        ],
    )?
    .raw())
}
