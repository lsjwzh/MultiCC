//! Sanity checks for MultiCC's managed Codex session homes.
//!
//! Native chat gives each session a private `CODEX_HOME` so the resident Codex
//! app-server never shares credentials or rollout state with another session.
//! MultiCC supplies provider routing through `-c` overrides, so that home must
//! not carry provider configuration of its own. Codex itself, however, persists
//! project trust (`[projects."<path>"] trust_level = "trusted"`) into
//! `CODEX_HOME/config.toml` after the first launch. That is ordinary CLI state,
//! not provider configuration, and must not block resuming the session.

use std::{
    fs::OpenOptions,
    io::{self, Read},
    path::Path,
};

/// Top-level keys that would fight MultiCC's `-c` provider/model routing (or
/// move credentials somewhere else). Everything else — `projects`, `tui`,
/// `mcp_servers`, … — is harmless session-local CLI state.
const PROVIDER_KEYS: &[&str] = &[
    "model",
    "model_provider",
    "model_providers",
    "profiles",
    "profile",
    "model_catalog_json",
    "cli_auth_credentials_store",
];

const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub enum ConfigState {
    /// No `config.toml` at all.
    Missing,
    /// A config with no provider-routing keys (e.g. only project trust).
    ProviderFree,
    /// A readable config that sets provider/model/auth routing keys.
    HasProviderConfiguration,
    /// The file exists but cannot be parsed, so its contents are unknown.
    Unreadable,
}

fn read_bounded(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match OpenOptions::new().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid codex session config",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid codex session config",
        ));
    }
    Ok(Some(bytes))
}

/// Classify a session-home `config.toml` for the resume guard.
pub fn config_state(path: &Path) -> ConfigState {
    let bytes = match read_bounded(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return ConfigState::Missing,
        Err(_) => return ConfigState::Unreadable,
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return ConfigState::Unreadable;
    };
    let Ok(document) = text.parse::<toml_edit::DocumentMut>() else {
        return ConfigState::Unreadable;
    };
    if document.iter().any(|(key, _)| PROVIDER_KEYS.contains(&key)) {
        ConfigState::HasProviderConfiguration
    } else {
        ConfigState::ProviderFree
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(dir: &Path, body: &str) -> std::path::PathBuf {
        let path = dir.join("config.toml");
        fs::write(&path, body).unwrap();
        path
    }

    fn temp() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-codex-session-config-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_config_is_clean() {
        let dir = temp();
        assert_eq!(config_state(&dir.join("config.toml")), ConfigState::Missing);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn project_trust_is_not_provider_configuration() {
        let dir = temp();
        let path = write(
            &dir,
            "[projects.\"/Users/me/project\"]\ntrust_level = \"trusted\"\n\n[tui]\nscreen_reader_detection_done = true\n",
        );
        assert_eq!(config_state(&path), ConfigState::ProviderFree);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_routing_is_rejected() {
        let dir = temp();
        for body in [
            "model = \"gpt-6.2-sol\"\n",
            "model_provider = \"custom\"\n",
            "[model_providers.custom]\nbase_url = \"https://example.com\"\n",
            "[profiles.fast]\nmodel = \"gpt-6.2-sol\"\n",
        ] {
            let path = write(&dir, body);
            assert_eq!(
                config_state(&path),
                ConfigState::HasProviderConfiguration,
                "{body}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unparseable_config_is_not_trusted() {
        let dir = temp();
        let path = write(&dir, "this is = = not toml");
        assert_eq!(config_state(&path), ConfigState::Unreadable);
        let _ = fs::remove_dir_all(&dir);
    }
}
