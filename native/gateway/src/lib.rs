//! `multicc-gateway` — the pure-Rust MultiCC HTTP/WebSocket server.

pub use multicc_cli_bridges::{
    acp_bridge, agy_resident, cli_bin, cli_relay_attachments, cli_relay_mcp_tunnel,
    cli_relay_skills, codex_bridge, router_mcp, voice_acp_agent, zcode_bridge, zcode_terminal,
};
pub use multicc_cli_relay::{
    agy_relay_client, agy_remote_bridge, claude_relay_client, codex_relay_client,
};
pub use multicc_relay_transport::{
    claude_sdk_bridge, cli_relay_bridge, cli_relay_client, egress_runtime, host_exec, outbound,
    ws_chat_hub, ws_handshake, ws_registry, ws_tls,
};

pub mod agy_remote_login;
pub mod app;
pub mod args;
pub mod auth_control;
pub mod daemon;
pub mod effort_catalog_update;
pub mod forward;
pub mod intelligence_catalog_update;
pub mod lan_discovery;
pub mod remote_child;
pub mod router_tools;
pub mod skydive;
#[doc(hidden)]
pub mod standalone_update;
pub mod task_eval_rules_update;
pub mod terminal;
pub mod ws_agy_relay;
pub mod ws_chat;
mod ws_chat_native;
pub mod ws_claude_relay;
pub mod ws_codex_relay;
pub mod ws_machines;
pub mod ws_probe;
pub mod ws_remote_screen;
pub mod ws_skydive;
pub mod ws_terminal;
pub mod ws_tts;
pub mod ws_voice;

static RESTART_GENERATION: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Capture a restart marker once before serving requests. This also supports
/// launchd, whose static environment cannot carry a newly created generation.
pub fn init_restart_generation(package_root: &std::path::Path) -> bool {
    let root = app::App::data_root_from_env(package_root);
    let marker = std::fs::read_to_string(root.join(".restart-generation")).ok();
    let valid = |s: &str| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let marker = marker.map(|s| s.trim().to_owned()).filter(|s| valid(s));
    let exact = marker.is_some();
    let _ = RESTART_GENERATION.set(marker);
    exact
}

pub fn restart_generation() -> Option<&'static str> {
    RESTART_GENERATION.get().and_then(|value| value.as_deref())
}

/// Version of the front-door ⇄ Node contract. Must match the probe in
/// `scripts/build-rust-kernels.js` and `src/native/binding.js`.
pub const PROTOCOL_VERSION: u32 = 15;

pub fn version_line() -> String {
    format!(
        "multicc-gateway {PROTOCOL_VERSION} {}",
        env!("CARGO_PKG_VERSION")
    )
}
