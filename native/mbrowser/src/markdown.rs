use crate::actions::normalize_url;
use crate::error::{MbError, MbResult};
use crate::policy::Policy;
use serde_json::{json, Value};
use std::time::Duration;

pub const DEFAULT_TIMEOUT_MS: u64 = 15_000;
pub const DEFAULT_MAX_BYTES: usize = 262_144;
pub const ACCEPT_MARKDOWN_HEADER: &str =
    "text/markdown, text/plain;q=0.9, text/html;q=0.5";

pub fn is_markdown_content_type(content_type: &str) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media_type == "text/markdown" || media_type == "text/x-markdown"
}

pub async fn fetch_markdown(
    raw_url: &str,
    timeout_ms: u64,
    max_bytes: usize,
    policy: &Policy,
) -> MbResult<Value> {
    let url = normalize_url(raw_url)?;
    let parsed = url::Url::parse(&url)
        .map_err(|e| MbError::usage(format!("fetch-md invalid URL `{raw_url}`: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(MbError::usage(format!(
            "fetch-md only supports http/https URLs (got `{}`)",
            parsed.scheme()
        )));
    }

    policy.check_navigation_url(&url, "fetch-md")?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms.max(100)))
        .user_agent(format!("mbrowser/{}", crate::version::VERSION))
        .build()
        .map_err(|e| MbError::new("http", format!("failed to build HTTP client: {e}")))?;

    let mut resp = client
        .get(&url)
        .header(reqwest::header::ACCEPT, ACCEPT_MARKDOWN_HEADER)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                MbError::new(
                    "timeout",
                    format!("fetch-md timed out after {timeout_ms}ms for {url}"),
                )
            } else {
                MbError::new("http", format!("fetch-md request failed: {e}"))
            }
        })?;

    let final_url = resp.url().to_string();
    // Enforce domain policy on redirect target as well
    if final_url != url {
        policy.check_navigation_url(&final_url, "fetch-md")?;
    }

    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let is_markdown = is_markdown_content_type(&content_type);
    let markdown_tokens = resp
        .headers()
        .get("x-markdown-tokens")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());

    let mut buf: Vec<u8> = Vec::new();
    let mut truncated = false;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| MbError::new("http", format!("fetch-md read body failed: {e}")))?
    {
        if buf.len() >= max_bytes {
            truncated = true;
            break;
        }
        let remaining = max_bytes - buf.len();
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            truncated = true;
            break;
        } else {
            buf.extend_from_slice(&chunk);
        }
    }

    let bytes = buf.len();
    let content = String::from_utf8_lossy(&buf).into_owned();

    Ok(json!({
        "ok": true,
        "url": url,
        "finalUrl": final_url,
        "status": status,
        "contentType": content_type,
        "isMarkdown": is_markdown,
        "markdownTokens": markdown_tokens,
        "bytes": bytes,
        "truncated": truncated,
        "content": content,
    }))
}
