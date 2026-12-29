//! `multicc-cli-relay` — CLI relay clients, remote SSH/relay bridges, host relay
//! session engines (Agy/Claude/Codex), Agy model catalog/quota, and aux transport
//! decoupled from `multicc-gateway`'s `App`.

pub(crate) use multicc_cli_bridges::{
    cli_bin, cli_relay_attachments, cli_relay_mcp_tunnel, cli_relay_skills,
};
pub(crate) use multicc_relay_transport::{
    cli_relay_bridge, cli_relay_client, egress_runtime, host_exec,
};

pub mod agy_catalog;
pub mod agy_quota;
pub mod agy_relay_client;
pub mod agy_relay_session;
pub mod agy_remote_bridge;
mod agy_router_proxy;
pub mod aux_transport;
pub mod builtin_routes;
pub mod claude_relay_client;
pub mod claude_relay_session;
pub mod codex_relay_client;
pub mod codex_relay_session;

#[cfg(all(test, unix))]
pub(crate) use agy_relay_session as ws_agy_relay;
#[cfg(all(test, unix))]
pub(crate) use claude_relay_session as ws_claude_relay;
#[cfg(all(test, unix))]
pub(crate) use codex_relay_session as ws_codex_relay;

pub(crate) fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let nibble = |byte: u8| (byte as char).to_digit(16).map(|digit| digit as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes.get(index + 1).copied().and_then(nibble)?;
            let low = bytes.get(index + 2).copied().and_then(nibble)?;
            out.push(high << 4 | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}
