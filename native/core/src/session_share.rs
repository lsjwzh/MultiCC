//! Legacy session-share cryptography. Salts and HMAC keys are UTF-8 text, not hex-decoded.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub fn random(size: usize, token: bool) -> Result<String, String> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).map_err(|e| e.to_string())?;
    Ok(if token {
        URL_SAFE_NO_PAD.encode(bytes)
    } else {
        hex(&bytes)
    })
}
pub use crate::auth_security::{session_share_cookie as cookie, timing_safe_equal_text as equal};

pub fn hash(password: &str, salt: &str) -> Result<String, String> {
    crate::workspace_sharing::hash(password, salt).map_err(|error| error.message.to_string_lossy())
}
