//! `multicc-relay-transport` — WebSocket transport primitives, outbound TLS/HTTP,
//! CLI relay bridge/client, egress runtime, and host-exec plumbing shared with
//! `multicc-gateway` without depending on `App`.

pub(crate) use multicc_cli_bridges::{
    cli_bin, cli_relay_attachments, cli_relay_mcp_tunnel, cli_relay_skills, router_mcp,
};

pub mod claude_sdk_bridge;
pub mod cli_relay_bridge;
pub mod cli_relay_client;
pub mod egress_runtime;
pub mod host_exec;
pub mod outbound;
pub mod ws_chat_hub;
pub mod ws_handshake;
pub mod ws_registry;
pub mod ws_tls;
