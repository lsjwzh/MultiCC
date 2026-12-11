//! `multicc-cli-runner` — CLI turn execution, Codex App Server / NDJSON protocol
//! decoding, OpenCode log correlation, CLI account/vendor-provider env preparation,
//! session transcript store helpers, usage tracking, and prompt assembly decoupled
//! from `multicc-gateway`'s `App`.

use std::path::Path;

use multicc_core::{
    account_subscription::official_root,
    js::{self, JsValue as V},
    provider_store,
};
use serde_json::Value;

pub(crate) use multicc_cli_bridges::{cli_bin, router_mcp};
pub(crate) use multicc_cli_relay::codex_relay_client;
pub(crate) use multicc_relay_transport::{cli_relay_bridge, cli_relay_client};

pub mod cli_runner;
pub mod codex;
pub mod prompt_assembly;
pub mod store;
pub mod usage;

pub use store::optional_text;

pub(crate) fn is_role(row: &V, role: &str) -> bool {
    store::role(row).is_some_and(|value| value == role)
}

pub(crate) fn value(payload: Value) -> V {
    js::from_serde(&payload)
}

pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

/// Read an isolated CLI API key from `<home>/.multicc/official-accounts/cli-keys/<cli>/<id>.json`.
/// Shared by native CLI spawn env preparation and the account-management API.
pub async fn read_cli_key(home: &Path, cli: &str, id: &str) -> Result<Option<String>, String> {
    if !matches!(cli, "commandcode" | "opencode") || !multicc_core::official_accounts::valid_id(id)
    {
        return Ok(None);
    }
    let file = official_root(home)
        .join("cli-keys")
        .join(cli)
        .join(format!("{id}.json"));
    blocking(move || {
        if !std::fs::symlink_metadata(&file)
            .ok()
            .is_some_and(|m| m.is_file())
        {
            return Ok(None);
        }
        let value = provider_store::read(&file)
            .ok()
            .flatten()
            .filter(Value::is_object)
            .unwrap_or_default();
        let key = value
            .get("apiKey")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|key| {
                (8..=512).contains(&key.len()) && key.bytes().all(|b| (0x21..=0x7e).contains(&b))
            })
            .map(str::to_owned);
        Ok(key)
    })
    .await
}
