//! Standalone CLI protocol bridges, binary discovery, MCP router/tunnel, and
//! relay attachment/skill helpers extracted from `multicc-gateway`.
//!
//! This crate has zero dependency on `multicc-gateway`, `axum`, or `App` state,
//! so changes to CLI bridges can be compiled and unit-tested independently
//! without rebuilding the full gateway server.

pub mod acp_bridge;
pub mod agy_resident;
pub mod cli_bin;
pub mod cli_relay_attachments;
pub mod cli_relay_mcp_tunnel;
pub mod cli_relay_skills;
pub mod codex_bridge;
pub mod router_mcp;
pub mod voice_acp_agent;
pub mod windows_registry;
pub mod zcode_bridge;
pub mod zcode_terminal;
