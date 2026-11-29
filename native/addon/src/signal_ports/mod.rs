//! Batch 21: notification hosts, trigger producers and live runner observation.
mod annotation;
mod attribution;
mod attribution_prompt;
mod attribution_prompt_text;
mod attribution_retrieval;
mod aux_log;
mod events_host;
mod liveness;
mod processing;
mod provider;
mod provider_tail;
mod provider_text;
mod push_host;
mod stalled;
mod trigger_policy;
mod trigger_resources;
mod triggers;
mod util;
mod watchdog;
use napi_derive::napi;
use util::*;

#[napi]
pub fn signal_ports_api(
    env: napi::Env,
    ports: napi::bindgen_prelude::Unknown<'_>,
) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let p = fields(ports, &[("ports", ports)])?;
    // Configuration is lazy: constructing another owner must not freeze HOME/dataDir.
    let out = fields(
        p,
        &[
            ("auxLog", aux_log::api(p)?),
            ("eventsHost", events_host::api(p)?),
            ("pushHost", push_host::api(p)?),
            ("liveness", liveness::api(p)?),
            ("processingWatchdog", processing::api(p)?),
            ("stalledRecovery", stalled::api(p)?),
            ("providerWatchdog", provider::api(p)?),
            ("triggers", triggers::api(p)?),
            ("attribution", attribution::api(p)?),
        ],
    )?;
    call(
        out.global()?.get(c"Object")?,
        c"defineProperty",
        &[
            out,
            text(p, "annotation")?,
            fields(
                p,
                &[
                    ("enumerable", flag(p, true)?),
                    (
                        "get",
                        function(p, "get annotation", 0, 0, |p, _| annotation::get_api(p))?,
                    ),
                ],
            )?,
        ],
    )?;
    Ok(out.raw())
}
