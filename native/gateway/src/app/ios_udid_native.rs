//! Native iOS OTA UDID Profile Service flow for `--no-node` standalone mode.
//!
//! Implements the three UDID endpoints without requiring a Node child:
//! * `GET  /ios-ota/udid.mobileconfig`  — issues a short-lived challenge token & `.mobileconfig`
//! * `POST /ios-ota/udid/callback/:tok` — extracts & validates Apple's signed plist reply, redirects 301
//! * `GET  /ios-ota/udid/result/:tok`   — renders the HTML result page (or JSON when requested)

use super::{express::RequestCtx, now_ms};
use base64::Engine;
use multicc_core::http_gate::{query_value, QueryValue};
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tokio::io::AsyncWriteExt;

const TTL_MS: i64 = 1_800_000; // 30 minutes
const MAX_ENTRIES: usize = 128;
const MAX_ACTIVE_DECODES: usize = 4;
const MAX_DECODE_OUTPUT: usize = 64 * 1024;

const CSP_HEADER: &str = "default-src 'none'; script-src 'self'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Clone, Debug)]
struct PendingEntry {
    challenge: String,
    base: String,
    expires_at: i64,
    busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceInfo {
    udid: String,
    product: String,
    version: String,
    device_name: String,
    challenge: String,
}

#[derive(Clone, Debug)]
struct ResultEntry {
    device: DeviceInfo,
    expires_at: i64,
}

#[derive(Default)]
struct UdidStore {
    pending: HashMap<String, PendingEntry>,
    results: HashMap<String, ResultEntry>,
    active_decodes: usize,
}

impl UdidStore {
    fn cleanup(&mut self, now: i64) {
        self.pending.retain(|_, entry| entry.expires_at > now);
        self.results.retain(|_, entry| entry.expires_at > now);
    }
}

fn store() -> &'static Mutex<UdidStore> {
    static STORE: OnceLock<Mutex<UdidStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(UdidStore::default()))
}

fn private_headers() -> Vec<Value> {
    vec![
        json!(["Cache-Control", "no-store"]),
        json!(["Referrer-Policy", "no-referrer"]),
        json!(["X-Content-Type-Options", "nosniff"]),
    ]
}

fn text_response(status: u16, body: &str, mut headers: Vec<Value>) -> Value {
    if headers.is_empty() {
        headers = private_headers();
    }
    json!({
        "status": status,
        "contentType": "text/plain; charset=utf-8",
        "body": body,
        "headers": headers,
    })
}

fn bare_response(status: u16, headers: Vec<Value>) -> Value {
    json!({
        "status": status,
        "bare": true,
        "headers": headers,
    })
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn random_hex_64() -> Option<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).ok()?;
    Some(hex_encode(&bytes))
}

fn random_uuid_v4() -> Option<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).ok()?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    Some(format!(
        "{}-{}-{}-{}-{}",
        hex_encode(&b[0..4]),
        hex_encode(&b[4..6]),
        hex_encode(&b[6..8]),
        hex_encode(&b[8..10]),
        hex_encode(&b[10..16]),
    ))
}

fn is_hex_token(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_valid_udid(value: &str) -> bool {
    let bytes = value.as_bytes();
    let is_hex = |slice: &[u8]| slice.iter().all(|b| b.is_ascii_hexdigit());
    if bytes.len() == 40 {
        return is_hex(bytes);
    }
    if bytes.len() == 25 && bytes[8] == b'-' {
        return is_hex(&bytes[..8]) && is_hex(&bytes[9..]);
    }
    false
}

fn is_valid_device_meta(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b",._ -".contains(&b))
}

fn first_header(value: Option<&str>) -> String {
    value
        .unwrap_or_default()
        .split(',')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
}

fn resolve_base_url(ctx: &RequestCtx) -> String {
    let mut proto = first_header(ctx.headers.get("x-forwarded-proto"));
    if proto.is_empty() {
        if let Some(origin) = ctx.headers.get("origin") {
            let lower = origin.trim().to_ascii_lowercase();
            if lower.starts_with("https://") {
                proto = "https".to_owned();
            } else if lower.starts_with("http://") {
                proto = "http".to_owned();
            }
        }
    }
    let proto = match proto.as_str() {
        "https" => "https",
        "http" | "" => "http",
        _ => "https",
    };
    let host = {
        let forwarded = first_header(ctx.headers.get("x-forwarded-host"));
        if !forwarded.is_empty() {
            forwarded
        } else {
            first_header(ctx.headers.get("host"))
        }
    };
    let valid_host = (1..=255).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-:".contains(&b));
    let host = if valid_host {
        host
    } else {
        "127.0.0.1".to_owned()
    };
    format!("{proto}://{host}")
}

fn build_profile_xml(base: &str, token: &str, challenge: &str, uuid: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>PayloadContent</key><dict>
<key>URL</key><string>{}/ios-ota/udid/callback/{}</string>
<key>DeviceAttributes</key><array><string>UDID</string><string>PRODUCT</string><string>VERSION</string></array>
<key>Challenge</key><string>{}</string>
</dict>
<key>PayloadOrganization</key><string>MultiCC</string>
<key>PayloadDisplayName</key><string>MultiCC 获取设备 UDID</string>
<key>PayloadDescription</key><string>仅向你正在访问的 MultiCC 服务器发送设备 UDID、机型和系统版本，用于登记测试设备。不安装证书、VPN 或远程管理。</string>
<key>PayloadVersion</key><integer>1</integer>
<key>PayloadUUID</key><string>{}</string>
<key>PayloadIdentifier</key><string>com.multicc.udid.{}</string>
<key>PayloadType</key><string>Profile Service</string>
</dict></plist>"#,
        xml_escape(base),
        token,
        challenge,
        uuid,
        token
    )
}

fn render_result_html(device: Option<&DeviceInfo>) -> String {
    let content = match device {
        Some(dev) => {
            let mut label_parts = Vec::new();
            if !dev.product.is_empty() {
                label_parts.push(dev.product.as_str());
            }
            if !dev.version.is_empty() {
                label_parts.push(dev.version.as_str());
            }
            let label = label_parts.join(" · ");
            format!(
                r#"<h1>已获取设备 UDID</h1>
<p>设备信息已读取成功。这不代表设备已登记，也不代表 App 已安装。</p>
<label for="udid-value">设备 UDID</label>
<input id="udid-value" readonly autocomplete="off" spellcheck="false" value="{}">
<p>{}</p>
<button id="udid-copy" type="button">复制 UDID</button><p id="udid-copy-status" role="status" aria-live="polite"></p>
<p>请把 UDID 交给 App 发布者，在苹果开发者账号登记后，重新签名并发布包含本机 UDID 的 Ad Hoc 安装包。</p>
<p>此结果链接 30 分钟内有效，仅用于查看本次设备信息，请勿转发。服务器重启后结果会失效。</p>"#,
                xml_escape(&dev.udid),
                xml_escape(&label),
            )
        }
        None => "<h1>设备信息已过期</h1><p>请返回安装页重新获取 UDID，并安装新下载的描述文件。</p>"
            .to_owned(),
    };
    format!(
        r#"<!DOCTYPE html><html lang="zh"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><meta name="referrer" content="no-referrer">
<title>MultiCC — 设备 UDID</title><style>
*{{box-sizing:border-box}}body{{margin:0;padding:24px;background:#0d1117;color:#e6edf3;font:15px/1.8 -apple-system,BlinkMacSystemFont,sans-serif}}
main{{max-width:520px;margin:24px auto;padding:24px;background:#161b22;border:1px solid #30363d;border-radius:12px}}
h1{{font-size:21px}}p{{color:#b1bac4}}input{{width:100%;margin-top:8px;padding:12px;background:#0d1117;color:#e6edf3;border:1px solid #484f58;border-radius:6px;font:13px monospace}}
button{{padding:12px 20px;border:0;border-radius:8px;background:#238636;color:white;font:inherit;cursor:pointer}}a{{color:#58a6ff}}
</style></head><body><main>{content}<a href="/ios-ota">返回安装页</a></main>
<script src="/ios-udid-result.js"></script></body></html>"#
    )
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn extract_plist_xml(raw: &[u8]) -> Option<String> {
    let start = find_subslice(raw, b"<?xml").or_else(|| find_subslice(raw, b"<plist"))?;
    let tail = &raw[start..];
    let end_rel = find_subslice(tail, b"</plist>")?;
    let slice = &tail[..end_rel + b"</plist>".len()];
    std::str::from_utf8(slice).ok().map(str::to_owned)
}

fn parse_device_plist(xml: &str) -> Result<DeviceInfo, &'static str> {
    static XML_DECL: OnceLock<Regex> = OnceLock::new();
    static DOCTYPE_DECL: OnceLock<Regex> = OnceLock::new();
    static PLIST_WRAP: OnceLock<Regex> = OnceLock::new();
    static PAIR_RE: OnceLock<Regex> = OnceLock::new();

    let xml_decl = XML_DECL.get_or_init(|| Regex::new(r"(?s)^<\?xml\s[^?]*\?>\s*").unwrap());
    let doctype_decl = DOCTYPE_DECL.get_or_init(|| {
        Regex::new(
            r#"(?s)^<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1\.0//EN" "https?://www\.apple\.com/DTDs/PropertyList-1\.0\.dtd">\s*"#,
        )
        .unwrap()
    });
    let plist_wrap = PLIST_WRAP.get_or_init(|| {
        Regex::new(r#"(?s)^<plist\s+version="1\.0">\s*<dict>(.*)</dict>\s*</plist>$"#).unwrap()
    });
    let pair_re = PAIR_RE
        .get_or_init(|| Regex::new(r"<key>([A-Z0-9_]+)</key>\s*<string>([^<]*)</string>").unwrap());

    let trimmed = xml.trim();
    let without_xml = xml_decl.replace(trimmed, "");
    let without_doctype = doctype_decl.replace(&without_xml, "");
    let captures = plist_wrap
        .captures(&without_doctype)
        .ok_or("invalid_plist")?;
    let inner = captures.get(1).map(|m| m.as_str()).unwrap_or("");

    let mut values: HashMap<String, String> = HashMap::new();
    for cap in pair_re.captures_iter(inner) {
        let key = cap.get(1).map(|m| m.as_str()).unwrap_or("");
        let val = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        if values.contains_key(key)
            || val.len() > 256
            || val.bytes().any(|b| b == b'&' || b <= 0x1f)
        {
            return Err("invalid_field");
        }
        values.insert(key.to_owned(), val.to_owned());
    }
    let residual = pair_re.replace_all(inner, "");
    if !residual.trim().is_empty() {
        return Err("invalid_device");
    }

    let udid = values.get("UDID").cloned().unwrap_or_default();
    let challenge = values.get("CHALLENGE").cloned().unwrap_or_default();
    if !is_valid_udid(&udid) || !is_hex_token(&challenge) {
        return Err("invalid_device");
    }
    let product = values.get("PRODUCT").cloned().unwrap_or_default();
    let version = values.get("VERSION").cloned().unwrap_or_default();
    if (!product.is_empty() && !is_valid_device_meta(&product))
        || (!version.is_empty() && !is_valid_device_meta(&version))
    {
        return Err("invalid_field");
    }
    let device_name = values
        .get("DEVICE_NAME")
        .map(|s| s.trim().chars().take(80).collect::<String>())
        .unwrap_or_default();

    Ok(DeviceInfo {
        udid,
        product,
        version,
        device_name,
        challenge,
    })
}

async fn decode_via_openssl(raw: &[u8]) -> Option<String> {
    let mut child = tokio::process::Command::new("openssl")
        .args(["cms", "-verify", "-inform", "DER", "-noverify", "-binary"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .ok()?;
    let mut stdin = child.stdin.take()?;
    let bytes = raw.to_vec();
    let write_task = tokio::spawn(async move {
        let _ = stdin.write_all(&bytes).await;
        let _ = stdin.shutdown().await;
    });
    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .ok()?
        .ok()?;
    let _ = write_task.await;
    if !output.status.success() || output.stdout.len() > MAX_DECODE_OUTPUT {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// `GET /ios-ota/udid.mobileconfig`
pub async fn profile(ctx: &RequestCtx) -> Value {
    let headers = private_headers();
    let base = resolve_base_url(ctx);
    if !base.starts_with("https://") {
        return text_response(400, "请使用 HTTPS 地址获取 UDID。", headers);
    }
    if ctx
        .headers
        .get("sec-fetch-site")
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
    {
        return bare_response(403, headers);
    }

    let now = now_ms();
    let Some(token) = random_hex_64() else {
        return text_response(500, "无法生成临时请求令牌。", headers);
    };
    let Some(challenge) = random_hex_64() else {
        return text_response(500, "无法生成校验挑战值。", headers);
    };
    let Some(uuid) = random_uuid_v4() else {
        return text_response(500, "无法生成描述文件标识。", headers);
    };

    {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.cleanup(now);
        if guard.pending.len() + guard.results.len() >= MAX_ENTRIES {
            return text_response(429, "获取请求过多，请稍后重试。", headers);
        }
        guard.pending.insert(
            token.clone(),
            PendingEntry {
                challenge: challenge.clone(),
                base: base.clone(),
                expires_at: now + TTL_MS,
                busy: false,
            },
        );
    }

    let xml = build_profile_xml(&base, &token, &challenge, &uuid);
    let mut resp_headers = headers;
    resp_headers.push(json!([
        "Content-Disposition",
        "attachment; filename=\"multicc-udid.mobileconfig\""
    ]));
    json!({
        "status": 200,
        "contentType": "application/x-apple-aspen-config",
        "body": xml,
        "headers": resp_headers,
    })
}

/// `POST /ios-ota/udid/callback/:token`
pub async fn callback(token: &str, raw_body: Option<&Value>) -> Value {
    let headers = private_headers();
    let now = now_ms();

    let (expected_challenge, base) = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.cleanup(now);
        let active_decodes = guard.active_decodes;
        let Some(entry) = is_hex_token(token)
            .then(|| guard.pending.get_mut(token))
            .flatten()
        else {
            return text_response(
                410,
                "此请求已过期或已使用，请回到安装页重新获取 UDID。",
                headers,
            );
        };
        if entry.busy || active_decodes >= MAX_ACTIVE_DECODES {
            return text_response(429, "正在处理设备信息，请稍后重试。", headers);
        }
        if let Some(raw) = raw_body {
            if raw["kind"] == "error" {
                let status = if raw["status"].as_u64() == Some(413) {
                    413
                } else {
                    400
                };
                return text_response(status, "设备信息格式无效或超过大小限制。", headers);
            }
            if raw["kind"] != "buffer" {
                return text_response(400, "设备信息格式无效或超过大小限制。", headers);
            }
        } else {
            return text_response(400, "设备信息格式无效或超过大小限制。", headers);
        }
        entry.busy = true;
        let pair = (entry.challenge.clone(), entry.base.clone());
        guard.active_decodes += 1;
        pair
    };

    let release_slot = |remove_pending: bool| {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.active_decodes = guard.active_decodes.saturating_sub(1);
        if remove_pending {
            guard.pending.remove(token);
        } else if let Some(entry) = guard.pending.get_mut(token) {
            entry.busy = false;
        }
    };

    let b64 = raw_body.and_then(|v| v["base64"].as_str()).unwrap_or("");
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) else {
        release_slot(false);
        return text_response(
            400,
            "无法读取设备信息，请回到安装页重新获取 UDID。",
            headers,
        );
    };
    if bytes.is_empty() {
        release_slot(false);
        return text_response(
            400,
            "无法读取设备信息，请回到安装页重新获取 UDID。",
            headers,
        );
    }

    // Extract XML plist directly from the signed DER payload (zero external deps);
    // fall back to `openssl cms` only if DER chunking split the XML payload.
    let parsed = extract_plist_xml(&bytes).and_then(|xml| parse_device_plist(&xml).ok());
    let device = match parsed {
        Some(device) => Some(device),
        None => decode_via_openssl(&bytes)
            .await
            .and_then(|xml| parse_device_plist(&xml).ok()),
    };

    let Some(device) = device else {
        release_slot(false);
        return text_response(
            400,
            "无法读取设备信息，请回到安装页重新获取 UDID。",
            headers,
        );
    };

    if device.challenge != expected_challenge {
        release_slot(false);
        return text_response(400, "设备信息校验失败，请重新获取。", headers);
    }

    let Some(result_token) = random_hex_64() else {
        release_slot(false);
        return text_response(500, "无法保存设备信息，请稍后重试。", headers);
    };

    {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.active_decodes = guard.active_decodes.saturating_sub(1);
        guard.pending.remove(token);
        guard.results.insert(
            result_token.clone(),
            ResultEntry {
                device,
                expires_at: now_ms() + TTL_MS,
            },
        );
    }

    let mut redirect_headers = headers;
    redirect_headers.push(json!([
        "Location",
        format!("{base}/ios-ota/udid/result/{result_token}")
    ]));
    bare_response(301, redirect_headers)
}

fn wants_json(ctx: &RequestCtx) -> bool {
    if matches!(
        query_value(&ctx.original_url, "format"),
        QueryValue::Text(ref v) if v.eq_ignore_ascii_case("json")
    ) {
        return true;
    }
    let accept = ctx.headers.get("accept").unwrap_or("").to_ascii_lowercase();
    accept.contains("application/json") && !accept.contains("text/html")
}

/// `GET /ios-ota/udid/result/:token`
pub async fn result(token: &str, ctx: &RequestCtx) -> Value {
    let mut headers = private_headers();
    headers.push(json!(["X-Robots-Tag", "noindex, nofollow, noarchive"]));
    headers.push(json!(["Content-Security-Policy", CSP_HEADER]));

    let now = now_ms();
    let (device, is_pending) = {
        let mut guard = store().lock().unwrap_or_else(|e| e.into_inner());
        guard.cleanup(now);
        if is_hex_token(token) {
            let found = guard.results.get(token).map(|entry| entry.device.clone());
            let pending = found.is_none() && guard.pending.contains_key(token);
            (found, pending)
        } else {
            (None, false)
        }
    };

    if wants_json(ctx) {
        return match device {
            Some(dev) => json!({
                "status": 200,
                "body": {
                    "ok": true,
                    "status": "ready",
                    "udid": dev.udid,
                    "product": dev.product,
                    "version": dev.version,
                    "deviceName": dev.device_name,
                },
                "headers": headers,
            }),
            None if is_pending => json!({
                "status": 200,
                "body": {
                    "ok": true,
                    "status": "pending",
                    "udid": Value::Null,
                    "product": "",
                    "version": "",
                    "deviceName": "",
                },
                "headers": headers,
            }),
            None => json!({
                "status": 410,
                "body": {
                    "ok": false,
                    "status": "expired",
                    "error": "设备信息已过期或不存在",
                },
                "headers": headers,
            }),
        };
    }

    let status = if device.is_some() { 200 } else { 410 };
    let html = render_result_html(device.as_ref());
    json!({
        "status": status,
        "contentType": "text/html; charset=utf-8",
        "body": html,
        "headers": headers,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_and_parses_plist_embedded_in_pkcs7_der() {
        let challenge = "a".repeat(64);
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CHALLENGE</key>
    <string>{challenge}</string>
    <key>PRODUCT</key>
    <string>iPhone16,2</string>
    <key>UDID</key>
    <string>00008130-001A2B3C4D5E6F78</string>
    <key>VERSION</key>
    <string>21E236</string>
</dict>
</plist>"#
        );
        let mut fake_der = vec![0x30, 0x82, 0x05, 0x10, 0x06, 0x09];
        fake_der.extend_from_slice(xml.as_bytes());
        fake_der.extend_from_slice(&[0x31, 0x82, 0x01, 0x20, 0xaa, 0xbb]);

        let extracted = extract_plist_xml(&fake_der).expect("plist extracted from DER");
        let parsed = parse_device_plist(&extracted).expect("valid device plist");
        assert_eq!(parsed.udid, "00008130-001A2B3C4D5E6F78");
        assert_eq!(parsed.product, "iPhone16,2");
        assert_eq!(parsed.version, "21E236");
        assert_eq!(parsed.challenge, challenge);
    }

    #[test]
    fn rejects_invalid_udid_and_duplicate_keys() {
        let challenge = "b".repeat(64);
        let bad_udid = format!(
            r#"<plist version="1.0"><dict><key>UDID</key><string>not-a-udid</string><key>CHALLENGE</key><string>{challenge}</string></dict></plist>"#
        );
        assert!(parse_device_plist(&bad_udid).is_err());

        let dup = format!(
            r#"<plist version="1.0"><dict><key>UDID</key><string>00008130-001A2B3C4D5E6F78</string><key>UDID</key><string>00008130-001A2B3C4D5E6F78</string><key>CHALLENGE</key><string>{challenge}</string></dict></plist>"#
        );
        assert!(parse_device_plist(&dup).is_err());
    }
}
