use crate::error::{MbError, MbResult};
use crate::paths;
use regex::Regex;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

/// Opaque wrapper around a secret value so it can never be accidentally logged,
/// formatted into error messages, or serialized.
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn char_len(&self) -> usize {
        self.0.chars().count()
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

fn secret_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.-]{1,64}$").unwrap())
}

pub fn validate_secret_name(name: &str) -> MbResult<&str> {
    if !secret_name_re().is_match(name) {
        return Err(MbError::usage(
            "invalid secret name: must match ^[A-Za-z0-9_.-]{1,64}$",
        ));
    }
    Ok(name)
}

pub fn vault_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MULTICC_SECRETS_FILE") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = std::env::var("MULTICC_DATA_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home_dir().join(".multicc"));
    base.join("secrets.json")
}

pub fn load_secret(secret_name: &str) -> MbResult<SecretString> {
    load_secret_from_path(&vault_path(), secret_name)
}

pub fn load_secret_from_path(path: &Path, secret_name: &str) -> MbResult<SecretString> {
    validate_secret_name(secret_name)?;

    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(MbError::new(
                "secret_not_found",
                format!("secret `{secret_name}` not found (secrets vault does not exist)"),
            ));
        }
        Err(_) => {
            return Err(MbError::new(
                "vault_error",
                "unable to inspect secrets vault file",
            ));
        }
    };

    // Explicitly reject symlinks, directories, FIFOs, and non-regular files
    if !meta.file_type().is_file() {
        return Err(MbError::new(
            "vault_error",
            "secrets vault must be a regular file (symlinks are rejected)",
        ));
    }

    let bytes = fs::read(path)
        .map_err(|_| MbError::new("vault_error", "failed to read secrets vault file"))?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| MbError::new("vault_error", "secrets vault is not valid UTF-8"))?;
    let parsed: Value = serde_json::from_str(text)
        .map_err(|_| MbError::new("vault_error", "secrets vault is not valid JSON"))?;
    let rows = parsed.as_array().ok_or_else(|| {
        MbError::new(
            "vault_error",
            "secrets vault must contain a JSON array of secret entries",
        )
    })?;

    for row in rows {
        let Some(obj) = row.as_object() else {
            continue;
        };
        let Some(name) = obj.get("name").and_then(Value::as_str) else {
            continue;
        };
        if name == secret_name {
            let value = obj.get("value").and_then(Value::as_str).ok_or_else(|| {
                MbError::new(
                    "vault_error",
                    format!("secret `{secret_name}` entry has no string value"),
                )
            })?;
            return Ok(SecretString::new(value.to_string()));
        }
    }

    Err(MbError::new(
        "secret_not_found",
        format!("secret `{secret_name}` not found in secrets vault"),
    ))
}

/// Returns true if the vault value looks like an `otpauth://totp/...` URI.
pub fn is_otpauth_totp_uri(raw: &str) -> bool {
    let trimmed = raw.trim();
    trimmed
        .as_bytes()
        .get(..15)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"otpauth://totp/"))
}

fn is_otpauth_uri(raw: &str) -> bool {
    raw.as_bytes()
        .get(..10)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"otpauth://"))
}

/// Decode an RFC 4648 Base32 string (case-insensitive, ignoring ASCII whitespace
/// and `-`, accepting optional trailing `=` padding). Error messages never echo
/// the input secret.
pub fn decode_base32(input: &str) -> MbResult<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8 + 1);
    let mut bit_buf: u32 = 0;
    let mut bit_count: u32 = 0;
    let mut data_chars: usize = 0;
    let mut seen_padding = false;

    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() || b == b'-' {
            continue;
        }
        if b == b'=' {
            seen_padding = true;
            continue;
        }
        if seen_padding {
            return Err(MbError::new(
                "totp_error",
                "invalid Base32 TOTP secret: unexpected data after padding",
            ));
        }
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a',
            b'2'..=b'7' => b - b'2' + 26,
            _ => {
                return Err(MbError::new(
                    "totp_error",
                    "invalid Base32 TOTP secret: contains unsupported character",
                ));
            }
        };
        bit_buf = (bit_buf << 5) | u32::from(val);
        bit_count += 5;
        data_chars += 1;
        while bit_count >= 8 {
            bit_count -= 8;
            out.push(((bit_buf >> bit_count) & 0xff) as u8);
        }
    }

    if out.is_empty() {
        return Err(MbError::new(
            "totp_error",
            "invalid Base32 TOTP secret: empty key",
        ));
    }
    if matches!(data_chars % 8, 1 | 3 | 6) {
        return Err(MbError::new(
            "totp_error",
            "invalid Base32 TOTP secret: malformed length",
        ));
    }
    Ok(out)
}

/// RFC 2104 HMAC-SHA1.
fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha1::digest(key);
        k_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }

    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }

    let mut inner = Sha1::new();
    inner.update(ipad);
    inner.update(message);
    let inner_digest = inner.finalize();

    let mut outer = Sha1::new();
    outer.update(opad);
    outer.update(inner_digest);
    let outer_digest = outer.finalize();

    let mut out = [0u8; 20];
    out.copy_from_slice(&outer_digest);
    out
}

struct TotpConfig {
    key: Vec<u8>,
    digits: u32,
    period: u64,
}

fn parse_totp_config(raw_secret_or_uri: &str) -> MbResult<TotpConfig> {
    let trimmed = raw_secret_or_uri.trim();
    if trimmed.is_empty() {
        return Err(MbError::new("totp_error", "TOTP secret value is empty"));
    }

    if is_otpauth_uri(trimmed) {
        let parsed = Url::parse(trimmed)
            .map_err(|_| MbError::new("totp_error", "invalid otpauth TOTP URI"))?;
        if !parsed
            .host_str()
            .is_some_and(|h| h.eq_ignore_ascii_case("totp"))
        {
            return Err(MbError::new(
                "totp_error",
                "unsupported otpauth type: only totp is supported",
            ));
        }

        let mut secret_b32: Option<String> = None;
        let mut digits: u32 = 6;
        let mut period: u64 = 30;

        for (k, v) in parsed.query_pairs() {
            if k.eq_ignore_ascii_case("secret") {
                let s = v.trim();
                if !s.is_empty() {
                    secret_b32 = Some(s.to_string());
                }
            } else if k.eq_ignore_ascii_case("digits") {
                let d = v.trim().parse::<u32>().map_err(|_| {
                    MbError::new(
                        "totp_error",
                        "invalid TOTP digits parameter: expected 6..=8",
                    )
                })?;
                if !(6..=8).contains(&d) {
                    return Err(MbError::new(
                        "totp_error",
                        "invalid TOTP digits parameter: expected 6..=8",
                    ));
                }
                digits = d;
            } else if k.eq_ignore_ascii_case("period") {
                let p = v.trim().parse::<u64>().map_err(|_| {
                    MbError::new(
                        "totp_error",
                        "invalid TOTP period parameter: expected 1..=300",
                    )
                })?;
                if !(1..=300).contains(&p) {
                    return Err(MbError::new(
                        "totp_error",
                        "invalid TOTP period parameter: expected 1..=300",
                    ));
                }
                period = p;
            } else if k.eq_ignore_ascii_case("algorithm")
                && !v.trim().eq_ignore_ascii_case("SHA1")
            {
                return Err(MbError::new(
                    "totp_error",
                    "unsupported TOTP algorithm: only SHA1 is supported",
                ));
            }
        }

        let b32 = secret_b32.ok_or_else(|| {
            MbError::new(
                "totp_error",
                "otpauth TOTP URI is missing required secret parameter",
            )
        })?;
        let key = decode_base32(&b32)?;
        return Ok(TotpConfig {
            key,
            digits,
            period,
        });
    }

    let key = decode_base32(trimmed)?;
    Ok(TotpConfig {
        key,
        digits: 6,
        period: 30,
    })
}

/// Generate an RFC 6238 TOTP code for a specific UNIX timestamp (in seconds).
/// Accepts either a raw Base32 seed (defaults: 6 digits, 30s period, SHA1)
/// or an `otpauth://totp/...` URI. Returns an opaque `SecretString` so neither
/// the seed nor the generated OTP code can leak via `Debug`/`Display`.
pub fn generate_totp_at(raw_secret_or_uri: &str, unix_secs: u64) -> MbResult<SecretString> {
    let cfg = parse_totp_config(raw_secret_or_uri)?;
    let counter = unix_secs / cfg.period;
    let digest = hmac_sha1(&cfg.key, &counter.to_be_bytes());
    let offset = (digest[19] & 0x0f) as usize;
    let bin_code = ((u32::from(digest[offset]) & 0x7f) << 24)
        | (u32::from(digest[offset + 1]) << 16)
        | (u32::from(digest[offset + 2]) << 8)
        | u32::from(digest[offset + 3]);
    let modulus = 10u32.pow(cfg.digits);
    let otp = bin_code % modulus;
    Ok(SecretString::new(format!(
        "{otp:0width$}",
        width = cfg.digits as usize
    )))
}

/// Generate an RFC 6238 TOTP code for the current system wall-clock time.
pub fn generate_totp_now(raw_secret_or_uri: &str) -> MbResult<SecretString> {
    let unix_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| MbError::new("totp_error", "system clock is before UNIX epoch"))?
        .as_secs();
    generate_totp_at(raw_secret_or_uri, unix_secs)
}
