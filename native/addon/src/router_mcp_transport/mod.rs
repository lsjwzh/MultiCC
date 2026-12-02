use crate::event_push_ports::util::*;
use napi_derive::napi;

mod http;
mod stdio;

#[napi]
pub fn router_mcp_transport(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    Ok(defaulted_methods(
        ports,
        &[
            ("callBridge", 4, 4, http::bridge),
            ("runStdio", 1, 1, stdio::run),
        ],
    )?
    .raw())
}
