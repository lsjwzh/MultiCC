use crate::js::is_js_whitespace_char;

#[derive(Clone)]
pub struct Version {
    pub parts: [f64; 3],
    pub pre: String,
}
pub fn parse_version(s: &str) -> Option<Version> {
    let s = s.trim_matches(is_js_whitespace_char);
    let s = s.strip_prefix('v').unwrap_or(s);
    let (n, pre) = match s.split_once('-') {
        None => (s, ""),
        Some((n, pre))
            if !pre.is_empty()
                && pre
                    .bytes()
                    .all(|x| x.is_ascii_alphanumeric() || x == b'.' || x == b'-') =>
        {
            (n, pre)
        }
        _ => return None,
    };
    let mut parts = [0.; 3];
    for (i, v) in n.split('.').enumerate() {
        if i >= 3 || v.is_empty() || !v.bytes().all(|x| x.is_ascii_digit()) {
            return None;
        }
        parts[i] = v.parse().ok()?;
    }
    Some(Version {
        parts,
        pre: pre.into(),
    })
}
fn cmp(a: &Version, b: &Version) -> f64 {
    for (a, b) in a.parts.into_iter().zip(b.parts) {
        if a != b {
            return a - b;
        }
    }
    if a.pre == b.pre {
        0.
    } else if a.pre.is_empty() {
        1.
    } else if b.pre.is_empty() || a.pre < b.pre {
        -1.
    } else {
        1.
    }
}
pub fn compare(a: &str, b: &str) -> f64 {
    parse_version(a)
        .zip(parse_version(b))
        .map(|(a, b)| cmp(&a, &b))
        .unwrap_or(f64::NAN)
}
pub fn terms(s: &str) -> Option<Vec<(&str, Version)>> {
    let s = s.trim_matches(is_js_whitespace_char);
    if s == "*" || s.is_empty() {
        return Some(vec![]);
    }
    s.split(is_js_whitespace_char)
        .filter(|t| !t.is_empty())
        .map(|t| {
            let op = [">=", "<", "^", "="]
                .iter()
                .find(|op| t.starts_with(**op))
                .copied()
                .unwrap_or("");
            Some((op, parse_version(&t[op.len()..])?))
        })
        .collect()
}
pub fn satisfies(v: &str, s: &str) -> bool {
    let (Some(v), Some(terms)) = (parse_version(v), terms(s)) else {
        return false;
    };
    terms.into_iter().all(|(op, t)| {
        let n = cmp(&v, &t);
        match op {
            ">=" => n >= 0.,
            "<" => n < 0.,
            "^" => {
                let p = if t.parts[0] > 0. {
                    [t.parts[0] + 1., 0., 0.]
                } else {
                    [0., t.parts[1] + 1., 0.]
                };
                n >= 0.
                    && cmp(
                        &v,
                        &Version {
                            parts: p,
                            pre: String::new(),
                        },
                    ) < 0.
            }
            _ => n == 0.,
        }
    })
}
pub const ORDER: &[&str] = &[
    "update",
    "incompatible",
    "builtin",
    "installed",
    "installable",
    "unsupported",
];
pub const API_VERSION: u64 = 2;
pub const KEY_ID: &str = "catalog-2026-10";
pub const KEY_SPKI: &str = "MCowBQYDK2VwAyEAdfDhN/oSaq1KgWb7bn7RqaT7uovSmg/5Hg6iQNEtD1I=";
pub const SOURCES: &[&str] = &[
    "https://raw.githubusercontent.com/lsjwzh/multicc-plugins/main/index.json",
    "https://cdn.jsdelivr.net/gh/lsjwzh/multicc-plugins@main/index.json",
];

pub fn verify(body: &[u8], signature: &str, spki: &str) -> Result<(), &'static str> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use ring::signature::{UnparsedPublicKey, ED25519};

    let key = STANDARD
        .decode(spki)
        .map_err(|_| "invalid catalog public key")?;
    let raw = key
        .strip_prefix(b"\x30\x2a\x30\x05\x06\x03\x2b\x65\x70\x03\x21\x00")
        .filter(|key| key.len() == 32)
        .ok_or("invalid Ed25519 public key")?;
    let sig = STANDARD
        .decode(signature)
        .map_err(|_| "invalid catalog signature")?;
    UnparsedPublicKey::new(&ED25519, raw)
        .verify(body, &sig)
        .map_err(|_| "signature does not match the list")
}
