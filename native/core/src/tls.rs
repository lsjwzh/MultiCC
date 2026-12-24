//! Shared extra-CA loading helpers (`NODE_EXTRA_CA_CERTS`) for outbound TLS clients.
//!
//! All Rust `reqwest` clients enable both `rustls-tls-webpki-roots` (Mozilla CA bundle,
//! avoiding Windows' lazy AuthRoot/CTL store gaps) and `rustls-tls-native-roots`
//! (OS trust store / `SSL_CERT_FILE`). Adding `NODE_EXTRA_CA_CERTS` preserves Node.js
//! compatibility for self-signed relay gateways and enterprise/proxy roots.

use std::path::{Path, PathBuf};

const CERT_BEGIN: &str = "-----BEGIN CERTIFICATE-----";
const CERT_END: &str = "-----END CERTIFICATE-----";

/// Returns the configured `NODE_EXTRA_CA_CERTS` path when set and non-empty.
pub fn extra_ca_env_path() -> Option<PathBuf> {
    std::env::var_os("NODE_EXTRA_CA_CERTS")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Stable cache-key suffix reflecting the current `NODE_EXTRA_CA_CERTS` setting.
pub fn extra_ca_cache_key() -> String {
    extra_ca_env_path()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Extracts DER-encoded certificates from a PEM bundle, skipping malformed blocks
/// so one bad entry never disables TLS verification for the rest of the bundle.
pub fn parse_pem_der_certs(pem: &str) -> Vec<Vec<u8>> {
    use base64::Engine as _;
    let mut certs = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(CERT_BEGIN) {
        let body = &rest[start + CERT_BEGIN.len()..];
        let Some(stop) = body.find(CERT_END) else {
            break;
        };
        let encoded: String = body[..stop]
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .collect();
        if let Ok(der) = base64::engine::general_purpose::STANDARD.decode(&encoded) {
            if !der.is_empty() {
                certs.push(der);
            }
        }
        rest = &body[stop + CERT_END.len()..];
    }
    certs
}

/// Loads DER-encoded extra root certificates from a PEM file path.
pub fn read_pem_der_certs(path: &Path) -> Vec<Vec<u8>> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    parse_pem_der_certs(&text)
}

/// Loads DER-encoded extra root certificates from `NODE_EXTRA_CA_CERTS`.
pub fn extra_ca_der_certs() -> Vec<Vec<u8>> {
    extra_ca_env_path()
        .map(|path| read_pem_der_certs(&path))
        .unwrap_or_default()
}

/// Appends any valid certificates from `NODE_EXTRA_CA_CERTS` to a `reqwest::ClientBuilder`.
pub fn apply_extra_ca_certs(mut builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
    for der in extra_ca_der_certs() {
        if let Ok(cert) = reqwest::Certificate::from_der(&der) {
            builder = builder.add_root_certificate(cert);
        }
    }
    builder
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_pem_der_certs_handles_multiple_blocks_and_skips_invalid() {
        let bundle = "\
# comment line
-----BEGIN CERTIFICATE-----
AQIDBA==
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
not!valid!base64!!!
-----END CERTIFICATE-----
-----BEGIN CERTIFICATE-----
BQYH
-----END CERTIFICATE-----
";
        let certs = parse_pem_der_certs(bundle);
        assert_eq!(certs, vec![vec![1, 2, 3, 4], vec![5, 6, 7]]);
    }

    #[test]
    fn read_pem_der_certs_returns_empty_for_missing_file() {
        let missing = std::env::temp_dir().join("multicc-nonexistent-extra-ca-file.pem");
        assert!(read_pem_der_certs(&missing).is_empty());
    }
}
