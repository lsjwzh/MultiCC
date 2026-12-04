use super::{FileVault, VaultError};
use crate::{
    exact_secret::{normalize_secrets, redact_fragments},
    js::{JsString, JsValue},
};

impl FileVault {
    /// Apply the existing exact-value redaction to a single durable snapshot.
    /// The caller sees the sanitized text; the secret values stay in the vault.
    pub fn redact_memory_text(&self, text: JsString) -> Result<JsString, VaultError> {
        let secrets = self
            .read()?
            .into_values()
            .filter_map(|row| match row.get("value") {
                Some(JsValue::String(secret)) => Some(secret.clone()),
                _ => None,
            });
        Ok(redact_fragments(vec![text], &normalize_secrets(secrets))
            .into_iter()
            .next()
            .unwrap_or_default())
    }
}
