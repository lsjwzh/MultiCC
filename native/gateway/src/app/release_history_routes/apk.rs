use super::App;
use crate::outbound::Request;
use serde_json::{json, Value};
use std::{path::Path, time::Duration};
use tokio::{fs, io::AsyncReadExt};

const APK: &str = "multicc.apk";
const MANIFEST: &str = "multicc.apk.json";
const MAX_MANIFEST: usize = 16 * 1024;
const MAX_API: usize = 1024 * 1024;
const PROJECT: &str = "lsjwzh/MultiCC";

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

fn number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|&value| value > 0 && value <= 9_007_199_254_740_991)
}

async fn target(app: &App) -> Option<(String, u64)> {
    let text =
        String::from_utf8(limited(&app.package_root.join("app/pubspec.yaml"), 128 * 1024).await?)
            .ok()?;
    let version = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("version:"))?;
    let (name, code) = version.trim().split_once('+')?;
    let code = number(&json!(code))?;
    (!name.is_empty() && !name.contains(char::is_whitespace)).then(|| (name.to_owned(), code))
}

fn version_valid(version: &str) -> bool {
    let parts: Vec<_> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && (part.len() == 1 || !part.starts_with('0'))
                && part.bytes().all(|byte| byte.is_ascii_digit())
        })
}

fn hex(value: &Value, min: usize, max: usize) -> bool {
    value.as_str().is_some_and(|value| {
        (min..=max).contains(&value.len())
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn asset<'a>(release: &'a Value, name: &str, expected: &str) -> Option<&'a Value> {
    let mut rows = release["assets"]
        .as_array()?
        .iter()
        .filter(|a| a["name"] == name);
    let row = rows.next()?;
    (rows.next().is_none()
        && row["state"] == "uploaded"
        && row["browser_download_url"] == expected
        && number(&row["size"]).is_some())
    .then_some(row)
}

fn timestamp(value: &Value) -> Option<String> {
    let date = chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    Some(
        date.with_timezone(&chrono::Utc)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    )
}

async fn remote(
    app: &App,
    version: &str,
    tag: &str,
    download: &str,
) -> Result<Value, (&'static str, &'static str)> {
    let pin = limited(
        &app.package_root.join("app/android/release-cert.sha256"),
        256,
    )
    .await
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .map(|pin| Value::String(pin.trim().to_ascii_lowercase()))
    .filter(|pin| hex(pin, 64, 64))
    .ok_or(("invalid", "signer_pin_invalid"))?;
    let api = format!("https://api.github.com/repos/{PROJECT}/releases/tags/{tag}");
    let mut request = Request::get(
        api.parse().expect("constant GitHub origin and valid tag"),
        Duration::from_secs(10),
    );
    request.headers = vec![
        ("user-agent".into(), "multicc-apk-distribution/1.0".into()),
        ("accept".into(), "application/vnd.github+json".into()),
    ];
    request.max_body = Some(MAX_API);
    let reply = app
        .outbound
        .send(request)
        .await
        .map_err(|_| ("unknown", "release_unavailable"))?;
    if reply.status == 404 {
        return Err(("missing", "release_missing"));
    }
    if reply.status != 200 {
        return Err(("unknown", "release_unavailable"));
    }
    let release: Value =
        serde_json::from_slice(&reply.body).map_err(|_| ("invalid", "release_invalid"))?;
    if release["tag_name"] != tag || release["draft"] == true || release["prerelease"] == true {
        return Err(("invalid", "release_invalid"));
    }
    let apk = asset(&release, APK, download).ok_or(("missing", "asset_missing"))?;
    let manifest_url = format!("{download}.json");
    let metadata = asset(&release, MANIFEST, &manifest_url).ok_or(("missing", "asset_missing"))?;
    if number(&metadata["size"]).unwrap_or_default() > MAX_MANIFEST as u64 {
        return Err(("missing", "asset_missing"));
    }
    let redirects = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() < 3
            && attempt.url().scheme() == "https"
            && matches!(
                attempt.url().host_str(),
                Some(
                    "github.com"
                        | "release-assets.githubusercontent.com"
                        | "objects.githubusercontent.com"
                )
            )
        {
            attempt.follow()
        } else {
            attempt.error("unexpected APK release redirect")
        }
    });
    let client = reqwest::Client::builder()
        .redirect(redirects)
        .timeout(Duration::from_secs(10))
        .user_agent("multicc-apk-distribution/1.0")
        .build()
        .map_err(|_| ("unknown", "manifest_unavailable"))?;
    let mut reply = client
        .get(manifest_url)
        .send()
        .await
        .map_err(|_| ("unknown", "manifest_unavailable"))?;
    if reply.status() == 404 {
        return Err(("missing", "manifest_missing"));
    }
    if !reply.status().is_success() {
        return Err(("unknown", "manifest_unavailable"));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = reply
        .chunk()
        .await
        .map_err(|_| ("unknown", "manifest_unavailable"))?
    {
        if bytes.len() + chunk.len() > MAX_MANIFEST {
            return Err(("invalid", "manifest_invalid"));
        }
        bytes.extend_from_slice(&chunk);
    }
    let meta: Value =
        serde_json::from_slice(&bytes).map_err(|_| ("invalid", "manifest_invalid"))?;
    let built = timestamp(&meta["builtAt"]).ok_or(("invalid", "manifest_invalid"))?;
    let mtime = timestamp(&apk["updated_at"]).unwrap_or_else(|| built.clone());
    let name = meta["versionName"]
        .as_str()
        .filter(|name| {
            name.len() <= 80
                && name
                    .as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .ok_or(("invalid", "manifest_invalid"))?;
    let code = meta["versionCode"]
        .as_u64()
        .and_then(|_| number(&meta["versionCode"]))
        .ok_or(("invalid", "manifest_invalid"))?;
    let release_version = meta
        .get("releaseVersion")
        .filter(|v| !v.is_null())
        .unwrap_or(&meta["serverVersion"]);
    let size = apk["size"]
        .as_u64()
        .ok_or(("invalid", "manifest_invalid"))?;
    if meta["schemaVersion"] != 1
        || meta["releaseTag"] != tag
        || release_version != version
        || meta["size"].as_u64() != Some(size)
        || !hex(&meta["sha256"], 64, 64)
        || meta["signerSha256"] != pin
        || !hex(&meta["gitCommit"], 40, 64)
    {
        return Err(("invalid", "manifest_invalid"));
    }
    Ok(
        json!({"exists":true,"source":"release","downloadUrl":download,
        "remoteState":"available","versionName":name,"versionCode":code,
        "size":size,"mtime":mtime,"builtAt":built,"sha256":meta["sha256"],
        "signerSha256":pin,"gitCommit":meta["gitCommit"]}),
    )
}

pub(super) async fn info(app: &App) -> Value {
    let package = limited(&app.package_root.join("package.json"), MAX_API)
        .await
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let version = package["version"].as_str().unwrap_or_default().trim();
    let tag = version_valid(version).then(|| format!("v{version}"));
    let download = tag
        .as_ref()
        .map(|tag| format!("https://github.com/{PROJECT}/releases/download/{tag}/{APK}"));
    let mut result = json!({"exists":false,"localExists":false,"source":null,"downloadUrl":null,
        "releaseTag":tag,"releaseUrl":download,"remoteState":"invalid_version","current":false,"localCurrent":false});
    let target = target(app).await;
    if let Some((name, code)) = &target {
        result["targetVersionName"] = json!(name);
        result["targetVersionCode"] = json!(code);
    }
    let mut local = false;
    if let Ok(stat) = fs::symlink_metadata(app.public_dir.join(APK)).await {
        if stat.is_file() && stat.len() > 0 {
            local = true;
            let data = limited(&app.public_dir.join(MANIFEST), MAX_MANIFEST)
                .await
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .unwrap_or_default();
            result["exists"] = json!(true);
            result["localExists"] = json!(true);
            result["source"] = json!("local");
            result["downloadUrl"] = json!("/multicc.apk");
            result["remoteState"] = json!("skipped_local");
            result["size"] = json!(stat.len());
            if let Ok(mtime) = stat.modified() {
                result["mtime"] = json!(chrono::DateTime::<chrono::Utc>::from(mtime)
                    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
            }
            if let Some(name) = data["versionName"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                result["versionName"] = json!(name.chars().take(80).collect::<String>());
            }
            if let Some(code) = number(&data["versionCode"]) {
                result["versionCode"] = json!(code);
            }
        }
    }
    if !local {
        if let (Some(tag), Some(download)) = (tag, download) {
            match remote(app, version, &tag, &download).await {
                Ok(Value::Object(fields)) => {
                    result.as_object_mut().expect("APK DTO").extend(fields)
                }
                Ok(_) => unreachable!("verified release DTO is an object"),
                Err((state, reason)) => {
                    result["remoteState"] = json!(state);
                    result["remoteReason"] = json!(reason);
                }
            }
        }
    }
    let current = target
        .is_some_and(|(name, code)| result["versionName"] == name && result["versionCode"] == code);
    result["current"] = json!(current);
    result["localCurrent"] = json!(local && current);
    result
}
