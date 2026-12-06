//! `GET /api/ios-ota-info` and `GET /ios-ota/manifest.plist` without a Node
//! child, ported from the retired `src/ios-ota.js`.
//!
//! A locally built IPA lives at `public/multicc-ios.ipa` with a small JSON
//! sidecar (`public/multicc-ios.ipa.json`) written atomically by
//! `scripts/publish-ipa.sh`; a new publish is picked up on the next request.
//!
//! iOS installs over the air through a manifest plist whose asset URL must be
//! absolute, and installation only succeeds over HTTPS. The same server is
//! reached through loopback, LAN or Tailscale Funnel, so the manifest is
//! rendered per request from the caller's own scheme/host: `X-Forwarded-*`
//! first, because Funnel terminates TLS on the tailnet host and proxies to
//! loopback.
use super::App;
use serde_json::{json, Value};
use std::path::Path;
use tokio::{fs, io::AsyncReadExt};

const IPA: &str = "multicc-ios.ipa";
const SIDECAR: &str = "multicc-ios.ipa.json";
const MAX_SIDECAR: usize = 16 * 1024;
const NO_STORE: &[(&str, &str)] = &[
    ("Cache-Control", "no-store, no-cache, must-revalidate"),
    ("Pragma", "no-cache"),
];

async fn limited(path: &Path, max: usize) -> Option<Vec<u8>> {
    let stat = fs::symlink_metadata(path).await.ok()?;
    if !stat.is_file() || stat.len() == 0 || stat.len() > max as u64 {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .await
        .ok()?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    (bytes.len() <= max).then_some(bytes)
}

fn iso(value: chrono::DateTime<chrono::Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn sidecar_value<'a>(sidecar: &'a Value, key: &str) -> Option<&'a str> {
    sidecar[key].as_str().map(str::trim)
}

/// `^[0-9A-Za-z][0-9A-Za-z._-]{0,79}$`
fn version_like(value: &str) -> bool {
    (1..=80).contains(&value.len())
        && value
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// `^[a-z0-9][a-z0-9.-]{1,127}$` with the `/i` flag: bundle identifiers such
/// as `com.multicc.multiccApp` carry uppercase letters.
fn bundle_like(value: &str) -> bool {
    (2..=128).contains(&value.len())
        && value
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b))
}

struct Local {
    exists: bool,
    size: u64,
    mtime: Option<String>,
    version_name: Option<String>,
    bundle_id: Option<String>,
    version_code: Option<String>,
    title: Option<String>,
    sha256: Option<String>,
    built_at: Option<String>,
}

/// `lstat` deliberately rejects symlinks: a public download must never turn a
/// fixed filename into an arbitrary host-file capability. A missing or invalid
/// sidecar still leaves a downloadable IPA, just without installable metadata.
async fn read_local(app: &App) -> Local {
    let mut local = Local {
        exists: false,
        size: 0,
        mtime: None,
        version_name: None,
        bundle_id: None,
        version_code: None,
        title: None,
        sha256: None,
        built_at: None,
    };
    let Ok(stat) = fs::symlink_metadata(app.public_dir.join(IPA)).await else {
        return local;
    };
    if !stat.is_file() || stat.len() == 0 {
        return local;
    }
    local.exists = true;
    local.size = stat.len();
    local.mtime = stat
        .modified()
        .ok()
        .map(|mtime| iso(chrono::DateTime::<chrono::Utc>::from(mtime)));
    let Some(bytes) = limited(&app.public_dir.join(SIDECAR), MAX_SIDECAR).await else {
        return local;
    };
    let Ok(sidecar) = serde_json::from_slice::<Value>(&bytes) else {
        return local;
    };
    if !sidecar.is_object() {
        return local;
    }
    if let Some(name) = sidecar_value(&sidecar, "versionName").filter(|v| version_like(v)) {
        local.version_name = Some(name.to_owned());
    }
    if let Some(id) = sidecar_value(&sidecar, "bundleId").filter(|v| bundle_like(v)) {
        local.bundle_id = Some(id.to_owned());
    }
    let code = match &sidecar["versionCode"] {
        Value::String(text) => version_like(text.trim()).then(|| text.trim().to_owned()),
        Value::Number(number) => number
            .as_u64()
            .filter(|&code| code > 0 && code <= 9_007_199_254_740_991)
            .map(|code| code.to_string()),
        _ => None,
    };
    local.version_code = code;
    if let Some(title) = sidecar_value(&sidecar, "title").filter(|t| !t.is_empty()) {
        local.title = Some(title.chars().take(80).collect());
    }
    if let Some(digest) = sidecar_value(&sidecar, "sha256").filter(|d| {
        d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        local.sha256 = Some(digest.to_owned());
    }
    if let Some(built) = sidecar_value(&sidecar, "builtAt")
        .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
    {
        local.built_at = Some(iso(built.with_timezone(&chrono::Utc)));
    }
    local
}

/// `GET /api/ios-ota-info`.
pub(super) async fn info(app: &App) -> Value {
    let local = read_local(app).await;
    let mut result = json!({
        "exists": false,
        "installable": false,
        "installPage": "/ios-ota",
        "downloadUrl": format!("/{IPA}"),
    });
    if !local.exists {
        return result;
    }
    let installable = local.bundle_id.is_some() && local.version_name.is_some();
    result["exists"] = json!(true);
    result["size"] = json!(local.size);
    if let Some(mtime) = local.mtime {
        result["mtime"] = json!(mtime);
    }
    if let Some(value) = local.version_name {
        result["versionName"] = json!(value);
    }
    if let Some(value) = local.version_code {
        result["versionCode"] = json!(value);
    }
    if let Some(value) = local.bundle_id {
        result["bundleId"] = json!(value);
    }
    if let Some(value) = local.title {
        result["title"] = json!(value);
    }
    if let Some(value) = local.sha256 {
        result["sha256"] = json!(value);
    }
    if let Some(value) = local.built_at {
        result["builtAt"] = json!(value);
    }
    result["installable"] = json!(installable);
    result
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

/// The caller's own origin: `X-Forwarded-*` first, the `Host` header second.
/// Anything unrecognised collapses to a safe placeholder rather than
/// reflecting attacker-controlled text into the plist.
/// The caller's own origin, from `X-Forwarded-Proto` / `X-Forwarded-Host` and
/// the `Host` header (each the first value of its header).
pub(super) fn absolute_base_url(
    x_forwarded_proto: Option<&str>,
    x_forwarded_host: Option<&str>,
    host: Option<&str>,
) -> String {
    let proto = {
        let forwarded = first_header(x_forwarded_proto);
        if forwarded.is_empty() {
            "http".to_owned()
        } else {
            forwarded
        }
    };
    let proto = if proto == "http" || proto == "https" {
        proto
    } else {
        "https".to_owned()
    };
    let host = {
        let forwarded = first_header(x_forwarded_host);
        if forwarded.is_empty() {
            first_header(host)
        } else {
            forwarded
        }
    };
    // host[:port] only -- never a path, and no XML/URL metacharacters.
    let valid = (1..=255).contains(&host.len())
        && host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-:".contains(&b));
    let host = if valid { host } else { "127.0.0.1".to_owned() };
    format!("{proto}://{host}")
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn manifest_xml(local: &Local, base_url: &str) -> String {
    let asset_url = format!("{base_url}/{IPA}");
    let title = local.title.as_deref().unwrap_or("MultiCC");
    // Apple's manifest contract: bundle-version is the app's CFBundleVersion
    // (build number), not the marketing version.
    let bundle_version = local
        .version_code
        .as_deref()
        .or(local.version_name.as_deref())
        .unwrap_or_default();
    [
        r#"<?xml version="1.0" encoding="UTF-8"?>"#,
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#,
        r#"<plist version="1.0">"#,
        "<dict>",
        "\t<key>items</key>",
        "\t<array>",
        "\t\t<dict>",
        "\t\t\t<key>assets</key>",
        "\t\t\t<array>",
        "\t\t\t\t<dict>",
        "\t\t\t\t\t<key>kind</key>",
        "\t\t\t\t\t<string>software-package</string>",
        "\t\t\t\t\t<key>url</key>",
        &format!("\t\t\t\t\t<string>{}</string>", xml_escape(&asset_url)),
        "\t\t\t\t</dict>",
        "\t\t\t</array>",
        "\t\t\t<key>metadata</key>",
        "\t\t\t<dict>",
        "\t\t\t\t<key>bundle-identifier</key>",
        &format!(
            "\t\t\t\t<string>{}</string>",
            xml_escape(local.bundle_id.as_deref().unwrap_or_default())
        ),
        "\t\t\t\t<key>bundle-version</key>",
        &format!("\t\t\t\t<string>{}</string>", xml_escape(bundle_version)),
        "\t\t\t\t<key>kind</key>",
        "\t\t\t\t<string>software</string>",
        "\t\t\t\t<key>title</key>",
        &format!("\t\t\t\t<string>{}</string>", xml_escape(title)),
        "\t\t\t</dict>",
        "\t\t</dict>",
        "\t</array>",
        "</dict>",
        "</plist>",
        "",
    ]
    .join("\n")
}

/// `GET /ios-ota/manifest.plist`, as the retired handler's answer: without a
/// parseable bundle id or version the plist cannot produce a working install,
/// so the handler answered a bare 404 instead of a broken manifest.
pub(super) async fn manifest(
    app: &App,
    x_forwarded_proto: Option<&str>,
    x_forwarded_host: Option<&str>,
    host: Option<&str>,
) -> Value {
    let local = read_local(app).await;
    let headers_json = Value::Array(
        NO_STORE
            .iter()
            .map(|(name, value)| json!([name, value]))
            .collect(),
    );
    if !local.exists || local.bundle_id.is_none() || local.version_name.is_none() {
        return json!({"status": 404, "bare": true, "headers": headers_json});
    }
    json!({
        "status": 200,
        "contentType": "text/xml; charset=utf-8",
        "body": manifest_xml(
            &local,
            &absolute_base_url(x_forwarded_proto, x_forwarded_host, host),
        ),
        "headers": headers_json,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local(bundle: Option<&str>, name: Option<&str>, code: Option<&str>) -> Local {
        Local {
            exists: true,
            size: 1,
            mtime: None,
            version_name: name.map(str::to_owned),
            bundle_id: bundle.map(str::to_owned),
            version_code: code.map(str::to_owned),
            title: Some("MultiCC".into()),
            sha256: None,
            built_at: None,
        }
    }

    #[test]
    fn the_manifest_uses_the_build_number_and_the_callers_origin() {
        let xml = manifest_xml(
            &local(Some("com.multicc.multiccApp"), Some("2.50.6"), Some("210")),
            &absolute_base_url(
                Some("https"),
                Some("MacBook.example.ts.net"),
                Some("127.0.0.1:3000"),
            ),
        );
        assert!(xml.contains("<string>https://macbook.example.ts.net/multicc-ios.ipa</string>"));
        assert!(xml.contains("<string>com.multicc.multiccApp</string>"));
        assert!(xml.contains("<key>bundle-version</key>\n\t\t\t\t<string>210</string>"));
        assert!(xml.ends_with("</plist>\n"));
    }

    #[test]
    fn the_bundle_version_falls_back_to_the_marketing_version() {
        let xml = manifest_xml(
            &local(Some("com.x.y"), Some("2.50.6"), None),
            "http://127.0.0.1",
        );
        assert!(xml.contains("<string>2.50.6</string>"));
    }

    #[test]
    fn the_origin_is_rendered_from_forwarded_headers_then_the_host() {
        assert_eq!(absolute_base_url(None, None, None), "http://127.0.0.1");
        assert_eq!(
            absolute_base_url(None, None, Some("Localhost:3000")),
            "http://localhost:3000"
        );
        assert_eq!(
            absolute_base_url(Some("HTTPS, http"), Some("a.example, b.example"), Some("h")),
            "https://a.example"
        );
        assert_eq!(
            absolute_base_url(Some("https"), Some("evil.example/<tag>"), Some("h")),
            "https://127.0.0.1"
        );
        assert_eq!(
            absolute_base_url(Some("javascript"), None, Some("Localhost:3000")),
            "https://localhost:3000"
        );
    }

    #[test]
    fn sidecar_values_are_escaped_and_validated() {
        let xml = manifest_xml(
            &Local {
                title: Some("a&b<c>\"'".into()),
                ..local(Some("com.x.y"), Some("1.0.0"), None)
            },
            "http://127.0.0.1",
        );
        assert!(xml.contains("<string>a&amp;b&lt;c&gt;&quot;&apos;</string>"));
        assert!(!version_like("-leading") && !version_like(""));
        assert!(bundle_like("com.multicc") && !bundle_like("a"));
        // The real bundle id is mixed case; the retired check was case-insensitive.
        assert!(bundle_like("com.multicc.multiccApp"));
        assert!(!bundle_like("com multicc") && !bundle_like("com/multicc"));
    }
}
