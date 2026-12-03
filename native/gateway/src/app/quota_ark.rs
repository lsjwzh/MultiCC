//! Ark quota is a bounded external CLI query. The gateway never needs a
//! compatibility process to parse the JSON or open the vendor login command.
use std::{ffi::OsString, io, process::Stdio, sync::Arc, time::Duration};

use multicc_core::{
    ark_quota,
    js::{
        serde::{js_string, js_to_number, truthy},
        JsString,
    },
    public_safety::sanitize_public_text,
};
use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

use super::super::App;

const MAX_OUTPUT: u64 = 8 * 1024 * 1024;

fn bin() -> OsString {
    std::env::var_os("ARKCLI_BIN")
        .filter(|arg| !arg.is_empty())
        .unwrap_or_else(|| "arkcli".into())
}

fn failure(status: &str, error: &str) -> Value {
    json!({"status":status,"error":error})
}

fn parse(raw: &str) -> Option<Value> {
    let utf16 = JsString::from_rust_str(raw);
    let range = ark_quota::object_range(utf16.as_units())?;
    serde_json::from_str(&utf16.slice_units(range.start, range.end).to_string_lossy()).ok()
}

fn number(input: Option<&Value>) -> Option<f64> {
    let n = js_to_number(input?);
    n.is_finite().then_some(n)
}

fn optional_text(input: &Value) -> Option<String> {
    truthy(input).then(|| js_string(input))
}

fn parse_item(item: &Value) -> Value {
    let periods: Vec<_> = item["periods"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|period| period.is_object())
        .map(|period| {
            let reset = if let Some(value) = period["reset_at"].as_str() {
                chrono::DateTime::parse_from_rfc3339(value)
                    .ok()
                    .map(|at| at.timestamp_millis() as f64)
            } else {
                number(period.get("reset_at"))
            };
            json!({"label":optional_text(&period["label"]).unwrap_or_default(),
                "used":number(period.get("used")),"total":number(period.get("total")),
                "percent":number(period.get("percent")),"resetAt":reset})
        })
        .collect();
    json!({"product":optional_text(&item["product"]).unwrap_or_default(),
        "edition":optional_text(&item["edition"]).unwrap_or_default(),
        "tier":optional_text(&item["tier"]),"seatId":optional_text(&item["seat_id"]),
        "subscribed":item["subscribed"] == true,"error":optional_text(&item["error"]),
        "periods":periods})
}

async fn read_bounded(reader: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader.take(MAX_OUTPUT + 1).read_to_end(&mut bytes).await?;
    if bytes.len() as u64 > MAX_OUTPUT {
        return Err(io::Error::other("CLI output exceeded the size limit"));
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn run(
    bin: OsString,
    args: &[&str],
    deadline: Duration,
) -> io::Result<(bool, String, String)> {
    let mut child = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("CLI stdout unavailable"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("CLI stderr unavailable"))?;
    let (status, stdout, stderr) = tokio::time::timeout(deadline, async {
        tokio::try_join!(child.wait(), read_bounded(stdout), read_bounded(stderr))
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "CLI timed out"))??;
    Ok((status.success(), stdout, stderr))
}

pub(super) async fn query(app: &Arc<App>) -> Value {
    app.account_subscription
        .run_with("ark-quota".into(), || async {
            let (_, stdout, stderr) = match run(
                bin(),
                &["usage", "plan", "--format", "json"],
                Duration::from_secs(45),
            )
            .await
            {
                Ok(output) => output,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return failure("needs_install", "arkcli not found on PATH");
                }
                Err(error) => {
                    return failure(
                        "unavailable",
                        &sanitize_public_text(Some(&error.to_string()), "arkcli query failed"),
                    )
                }
            };
            let Some(parsed) = parse(&stdout).or_else(|| parse(&stderr)) else {
                return failure(
                    "unavailable",
                    &sanitize_public_text(Some(&stderr), "no output"),
                );
            };
            if parsed["ok"] == false {
                let msg = optional_text(&parsed["error"]["message"])
                    .unwrap_or_else(|| "unknown error".into());
                let detail = sanitize_public_text(Some(&msg), "arkcli query failed");
                if ark_quota::needs_auth(&msg) || ark_quota::needs_auth(&stderr) {
                    return failure(
                        "needs_auth",
                        &format!("需要先运行 arkcli auth login 登录火山账号后再查询（{detail}）"),
                    );
                }
                return failure("unavailable", &detail);
            }
            let Some(items) = parsed["items"].as_array() else {
                return failure("unavailable", "items missing");
            };
            let items: Vec<_> = items
                .iter()
                .filter(|item| item.is_object())
                .map(parse_item)
                .collect();
            json!({"status":"ok","fetchedAt":super::super::now_ms(),
            "viewer":parsed["viewer"].as_object(),"items":items})
        })
        .await
}

pub(super) fn login() -> (u16, Value) {
    let mut cmd = Command::new(bin());
    cmd.args(["auth", "login", "volc-sso"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    match cmd.spawn() {
        Ok(mut child) => {
            let pid = child.id();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            (
                200,
                multicc_core::quota_routes::ark_login_started(Some(json!(pid))),
            )
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (404, failure("needs_install", "arkcli not found on PATH"))
        }
        Err(error) => (
            500,
            failure(
                "unavailable",
                &sanitize_public_text(Some(&error.to_string()), "spawn failed"),
            ),
        ),
    }
}

pub(super) async fn install() -> (u16, Value) {
    match run(
        "npm".into(),
        &["install", "-g", "@volcengine/ark-cli"],
        Duration::from_secs(240),
    )
    .await
    {
        Ok((true, _, _)) => (200, json!({"status":"ok"})),
        Ok((false, _, stderr)) => {
            let lines = stderr.lines().take(3).collect::<Vec<_>>().join("\n");
            let detail = sanitize_public_text(Some(&lines), "未知错误");
            (
                500,
                failure(
                    "error",
                    &format!("npm install -g @volcengine/ark-cli 失败：{detail}"),
                ),
            )
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (
            500,
            failure(
                "error",
                "未找到 npm，无法自动安装。请自行安装 @volcengine/ark-cli 后重试。",
            ),
        ),
        Err(error) => (
            500,
            failure(
                "error",
                &sanitize_public_text(Some(&error.to_string()), "install failed"),
            ),
        ),
    }
}
