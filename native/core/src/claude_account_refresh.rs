//! Stable account cadence and CLI credential-slot names.
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

pub fn service(dir: &str) -> String {
    let digest = Sha256::digest(dir.nfc().collect::<String>().as_bytes());
    format!(
        "Claude Code-credentials-{:02x}{:02x}{:02x}{:02x}",
        digest[0], digest[1], digest[2], digest[3]
    )
}

pub fn phase(id: &str, window: f64) -> f64 {
    let window = window.trunc();
    if window.is_nan() || window <= 0. {
        return 0.;
    }
    let digest = Sha256::digest(id.as_bytes());
    u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]) as f64 % window
}

pub fn valid_user(user: &str) -> bool {
    !user.is_empty()
        && user
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

pub fn orphan_id(name: &str) -> Option<&str> {
    let id = name.strip_suffix(".home")?;
    (id.len() == 16
        && id
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)))
    .then_some(id)
}
