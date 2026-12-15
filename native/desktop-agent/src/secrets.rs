//! Zero-context secret loader and RFC 6238 TOTP generator reading MultiCC's
//! local secrets.json vault (P1-5).
//! Never logs or echoes secret values, seeds, URIs, or generated OTP codes;
//! strictly refuses symlinked vault files.
use serde_json::{json, Value};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Wrapper for secret values, TOTP seeds, and generated OTP codes.
/// Always prints `[REDACTED]` in `Debug` and `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn char_len(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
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

pub fn is_valid_secret_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn secrets_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MULTICC_SECRETS_FILE") {
        if !explicit.trim().is_empty() {
            return PathBuf::from(explicit);
        }
    }
    if let Ok(data_dir) = std::env::var("MULTICC_DATA_DIR") {
        if !data_dir.trim().is_empty() {
            return PathBuf::from(data_dir).join("secrets.json");
        }
    }
    home_dir().join(".multicc").join("secrets.json")
}

fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT (0x400) catches junctions & symlinks on Windows.
        if meta.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

pub fn load_secret_from(path: &Path, secret_name: &str) -> Result<SecretString, &'static str> {
    if !is_valid_secret_name(secret_name) {
        return Err("bad-arguments");
    }
    let meta = std::fs::symlink_metadata(path).map_err(|_| "secret-not-found")?;
    if is_symlink_or_reparse(&meta) {
        return Err("secret-symlink-refused");
    }
    if !meta.is_file() {
        return Err("secret-invalid-store");
    }
    let raw = std::fs::read_to_string(path).map_err(|_| "secret-invalid-store")?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|_| "secret-invalid-store")?;
    let arr = parsed.as_array().ok_or("secret-invalid-store")?;
    for entry in arr {
        if entry.get("name").and_then(Value::as_str) == Some(secret_name) {
            if let Some(val) = entry.get("value").and_then(Value::as_str) {
                return Ok(SecretString::new(val));
            }
        }
    }
    Err("secret-not-found")
}

pub fn load_secret(secret_name: &str) -> Result<SecretString, &'static str> {
    load_secret_from(&secrets_path(), secret_name)
}

// --- Pure-Rust RFC 3174 SHA-1 & RFC 2104 HMAC-SHA1 ---

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for (slot, word_bytes) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word_bytes);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

fn hmac_sha1(key: &[u8], msg: &[u8]) -> [u8; 20] {
    let mut key_block = [0u8; 64];
    if key.len() > 64 {
        let hashed = sha1(key);
        key_block[..20].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(64 + msg.len());
    for &b in &key_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(msg);
    let inner_hash = sha1(&inner);

    let mut outer = Vec::with_capacity(64 + 20);
    for &b in &key_block {
        outer.push(b ^ 0x5C);
    }
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

// --- RFC 4648 Base32 & otpauth://totp/ URI Parser ---

pub fn decode_base32(input: &str) -> Result<Vec<u8>, &'static str> {
    let mut output = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits_left: u32 = 0;
    let mut data_chars: usize = 0;
    let mut seen_padding = false;

    for &b in input.as_bytes() {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b'-') {
            continue;
        }
        if b == b'=' {
            seen_padding = true;
            continue;
        }
        if seen_padding {
            return Err("totp-invalid-seed");
        }
        let val = match b {
            b'A'..=b'Z' => (b - b'A') as u32,
            b'a'..=b'z' => (b - b'a') as u32,
            b'2'..=b'7' => (b - b'2' + 26) as u32,
            _ => return Err("totp-invalid-seed"),
        };
        data_chars += 1;
        buffer = (buffer << 5) | val;
        bits_left += 5;
        if bits_left >= 8 {
            bits_left -= 8;
            output.push(((buffer >> bits_left) & 0xFF) as u8);
        }
    }

    let rem = data_chars % 8;
    if data_chars == 0 || matches!(rem, 1 | 3 | 6) || output.is_empty() {
        return Err("totp-invalid-seed");
    }
    Ok(output)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn is_otpauth_totp_uri(value: &str) -> bool {
    value
        .trim()
        .to_ascii_lowercase()
        .starts_with("otpauth://totp/")
}

struct TotpConfig {
    key: Vec<u8>,
    digits: u32,
    period: u64,
}

fn parse_totp_config(raw: &str) -> Result<TotpConfig, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("totp-invalid-seed");
    }

    if is_otpauth_totp_uri(trimmed) {
        let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
        let Some((_, query)) = without_frag.split_once('?') else {
            return Err("totp-invalid-uri");
        };
        if query.is_empty() {
            return Err("totp-invalid-uri");
        }

        let mut secret_param: Option<String> = None;
        let mut digits: u32 = 6;
        let mut period: u64 = 30;

        for pair in query.split('&') {
            if pair.is_empty() {
                continue;
            }
            let Some((k_raw, v_raw)) = pair.split_once('=') else {
                continue;
            };
            let k = percent_decode(k_raw).to_ascii_lowercase();
            let v = percent_decode(v_raw);
            match k.as_str() {
                "secret" => secret_param = Some(v),
                "digits" => {
                    let parsed = v.parse::<u32>().map_err(|_| "totp-invalid-params")?;
                    if !(6..=8).contains(&parsed) {
                        return Err("totp-invalid-params");
                    }
                    digits = parsed;
                }
                "period" => {
                    let parsed = v.parse::<u64>().map_err(|_| "totp-invalid-params")?;
                    if !(1..=300).contains(&parsed) {
                        return Err("totp-invalid-params");
                    }
                    period = parsed;
                }
                "algorithm" => {
                    let alg = v.to_ascii_uppercase();
                    if alg != "SHA1" && alg != "SHA-1" {
                        return Err("totp-unsupported-algorithm");
                    }
                }
                _ => {}
            }
        }

        let Some(seed) = secret_param.filter(|s| !s.is_empty()) else {
            return Err("totp-invalid-uri");
        };
        let key = decode_base32(&seed)?;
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

/// Computes an RFC 6238 SHA-1 TOTP code for raw key bytes at `unix_time`.
pub fn compute_totp_sha1_bytes(
    key: &[u8],
    digits: u32,
    period: u64,
    unix_time: u64,
) -> Result<SecretString, &'static str> {
    if key.is_empty() || !(6..=8).contains(&digits) || !(1..=300).contains(&period) {
        return Err("totp-invalid-params");
    }
    let counter = (unix_time / period).to_be_bytes();
    let digest = hmac_sha1(key, &counter);
    let offset = (digest[19] & 0x0F) as usize;
    let binary = (((digest[offset] & 0x7F) as u32) << 24)
        | ((digest[offset + 1] as u32) << 16)
        | ((digest[offset + 2] as u32) << 8)
        | (digest[offset + 3] as u32);
    let modulus = 10u32.pow(digits);
    let code = binary % modulus;
    Ok(SecretString::new(format!(
        "{:0width$}",
        code,
        width = digits as usize
    )))
}

/// Generates an RFC 6238 TOTP code from a raw Base32 seed or `otpauth://totp/...` URI at `unix_time`.
pub fn generate_totp_at(
    raw_seed_or_uri: &str,
    unix_time: u64,
) -> Result<SecretString, &'static str> {
    let cfg = parse_totp_config(raw_seed_or_uri)?;
    compute_totp_sha1_bytes(&cfg.key, cfg.digits, cfg.period, unix_time)
}

/// Generates an RFC 6238 TOTP code using the current wall-clock UTC time.
pub fn generate_totp_now(raw_seed_or_uri: &str) -> Result<SecretString, &'static str> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "totp-clock-error")?
        .as_secs();
    generate_totp_at(raw_seed_or_uri, now)
}

/// Resolves a vault secret for injection: generates a TOTP code if `force_totp` is set
/// or the vault value is an `otpauth://totp/` URI; otherwise returns the raw secret.
pub fn prepare_secret_for_injection(
    secret: &SecretString,
    force_totp: bool,
    unix_time: Option<u64>,
) -> Result<(SecretString, bool), &'static str> {
    let use_totp = force_totp || is_otpauth_totp_uri(secret.expose());
    if !use_totp {
        return Ok((secret.clone(), false));
    }
    let code = match unix_time {
        Some(ts) => generate_totp_at(secret.expose(), ts)?,
        None => generate_totp_now(secret.expose())?,
    };
    Ok((code, true))
}

/// Builds the zero-echo JSON response for `type-secret` (never includes seed, URI, or OTP).
pub fn secret_injection_response(secret_name: &str, is_totp: bool, length: usize) -> Value {
    json!({
        "ok": true,
        "secret": secret_name,
        "totp": is_totp,
        "length": length
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "multicc-secrets-test-{}-{}-{}",
            tag,
            std::process::id(),
            n
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rfc6238_sha1_official_test_vectors() {
        let key = b"12345678901234567890";
        assert_eq!(
            compute_totp_sha1_bytes(key, 8, 30, 59).unwrap().expose(),
            "94287082"
        );
        assert_eq!(
            compute_totp_sha1_bytes(key, 8, 30, 1_111_111_109)
                .unwrap()
                .expose(),
            "07081804"
        );
        assert_eq!(
            compute_totp_sha1_bytes(key, 8, 30, 1_234_567_890)
                .unwrap()
                .expose(),
            "89005924"
        );

        // Raw Base32 (case-insensitive, spaces/dashes, optional padding) defaults to 6 digits / 30s.
        let formatted_seed = "gezd-gnbv gy3t-qojq gezd-gnbv gy3t-qojq";
        assert_eq!(
            generate_totp_at(formatted_seed, 59).unwrap().expose(),
            "287082"
        );
    }

    #[test]
    fn otpauth_totp_uri_parsing_and_auto_detection() {
        let uri = "otpauth://totp/Example:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&issuer=Example&algorithm=SHA1&digits=8&period=30";
        assert!(is_otpauth_totp_uri(uri));
        assert_eq!(generate_totp_at(uri, 59).unwrap().expose(), "94287082");
        assert_eq!(
            generate_totp_at(uri, 1_111_111_109).unwrap().expose(),
            "07081804"
        );
        assert_eq!(
            generate_totp_at(uri, 1_234_567_890).unwrap().expose(),
            "89005924"
        );

        // Auto-detect otpauth://totp/ even when force_totp=false
        let vault_val = SecretString::new(uri);
        let (code, is_totp) = prepare_secret_for_injection(&vault_val, false, Some(59)).unwrap();
        assert!(is_totp);
        assert_eq!(code.expose(), "94287082");

        // Percent-encoded padding & default 6-digit URI
        let uri6 = "otpauth://totp/Demo?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ%3D%3D%3D%3D";
        assert_eq!(generate_totp_at(uri6, 59).unwrap().expose(), "287082");
    }

    #[test]
    fn symlink_vault_refusal() {
        let dir = temp_dir("symlink");
        let vault = dir.join("secrets.json");
        fs::write(
            &vault,
            r#"[{"name":"DEMO_2FA","value":"GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"}]"#,
        )
        .unwrap();

        let loaded = load_secret_from(&vault, "DEMO_2FA").unwrap();
        assert_eq!(loaded.expose(), "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");

        #[cfg(unix)]
        {
            let link = dir.join("secrets-link.json");
            std::os::unix::fs::symlink(&vault, &link).unwrap();
            assert_eq!(
                load_secret_from(&link, "DEMO_2FA"),
                Err("secret-symlink-refused")
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_inputs_never_leak_seed_or_uri() {
        let bad_seed = "BAD!SEED!9999!SENTINEL";
        let err1 = generate_totp_at(bad_seed, 59).unwrap_err();
        assert_eq!(err1, "totp-invalid-seed");
        assert!(!err1.contains(bad_seed));
        assert!(!err1.contains("SENTINEL"));

        let bad_alg_uri =
            "otpauth://totp/Corp?secret=GEZDGNBVGY3TQOJQ&algorithm=SHA256&issuer=LEAK_CHECK_URI";
        let err2 = generate_totp_at(bad_alg_uri, 59).unwrap_err();
        assert_eq!(err2, "totp-unsupported-algorithm");
        assert!(!err2.contains("GEZDGNBV"));
        assert!(!err2.contains("LEAK_CHECK_URI"));
        assert!(!err2.contains("otpauth://"));

        let bad_digits_uri = "otpauth://totp/Corp?secret=GEZDGNBVGY3TQOJQ&digits=9";
        let err3 = generate_totp_at(bad_digits_uri, 59).unwrap_err();
        assert_eq!(err3, "totp-invalid-params");
        assert!(!err3.contains("GEZDGNBV"));

        let bad_period_uri = "otpauth://totp/Corp?secret=GEZDGNBVGY3TQOJQ&period=0";
        let err4 = generate_totp_at(bad_period_uri, 59).unwrap_err();
        assert_eq!(err4, "totp-invalid-params");
        assert!(!err4.contains("GEZDGNBV"));
    }

    #[test]
    fn secret_string_and_response_json_redaction() {
        let uri =
            "otpauth://totp/Example?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=30";
        let secret = SecretString::new(uri);
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert!(!format!("{secret:?}").contains("GEZDGNBV"));

        let (otp, is_totp) = prepare_secret_for_injection(&secret, true, Some(59)).unwrap();
        assert!(is_totp);
        assert_eq!(format!("{otp:?}"), "[REDACTED]");
        assert_eq!(format!("{otp}"), "[REDACTED]");
        assert!(!format!("{otp:?}").contains("94287082"));

        let resp = secret_injection_response("DEMO_2FA", is_totp, otp.char_len());
        let serialized = serde_json::to_string(&resp).unwrap();
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["secret"], "DEMO_2FA");
        assert_eq!(resp["totp"], true);
        assert_eq!(resp["length"], 8);
        assert!(!serialized.contains("GEZDGNBV"));
        assert!(!serialized.contains(uri));
        assert!(!serialized.contains(otp.expose()));
    }
}
