//! Shared wire-level governance for oversized tool-output images in Codex
//! (`/responses`) and Claude (`/v1/messages`) inference requests.
//!
//! Designed with two watermarks (hysteresis):
//! - Requests at or below `soft_trigger_bytes` take a zero-parse fast path so
//!   normal traffic pays no JSON overhead and never disturbs prompt caches.
//! - Requests above `soft_trigger_bytes` prune the oldest tool-output images
//!   down to `target_bytes`, preserving text, `call_id` / `tool_use_id`
//!   pairings, user-uploaded images, and the most recent tool image output(s).
//! - On an upstream HTTP 413, `prune_value_for_upstream_413` performs one
//!   aggressive pass (even below `soft_trigger_bytes`, for stricter relays).

use serde_json::{json, Value};

/// Maximum incoming request body size accepted by local proxy / relay before
/// rejecting outright. Large enough to rescue an already-oversized multi-image
/// payload while still bounding memory against unbounded streams.
pub const HARD_READ_LIMIT_BYTES: usize = 64 * 1024 * 1024;

/// Zero-parse fast-path ceiling: requests at or below this size are forwarded
/// untouched.
pub const DEFAULT_SOFT_TRIGGER_BYTES: usize = 14 * 1024 * 1024;

/// Target size after normal pruning (6 MiB hysteresis below soft trigger so
/// subsequent turns do not immediately re-prune and bust prefix prompt caches).
pub const DEFAULT_TARGET_BYTES: usize = 8 * 1024 * 1024;

/// Target size used when upstream rejects a request with HTTP 413.
pub const AGGRESSIVE_413_TARGET_BYTES: usize = 4 * 1024 * 1024;

/// Local loopback proxy (`provider.rs`) forwarding ceiling after pruning.
pub const LOCAL_PROXY_MAX_FORWARD_BYTES: usize = 24 * 1024 * 1024;

/// Provider relay (`provider_relay.rs`) forwarding ceiling after pruning.
pub const RELAY_MAX_FORWARD_BYTES: usize = 30 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    CodexResponses,
    ClaudeMessages,
}

#[derive(Clone, Copy, Debug)]
pub struct PrunePolicy {
    pub soft_trigger_bytes: usize,
    pub target_bytes: usize,
    pub max_forward_bytes: usize,
    pub keep_recent_tool_image_outputs: usize,
}

impl PrunePolicy {
    pub const fn local_proxy() -> Self {
        Self {
            soft_trigger_bytes: DEFAULT_SOFT_TRIGGER_BYTES,
            target_bytes: DEFAULT_TARGET_BYTES,
            max_forward_bytes: LOCAL_PROXY_MAX_FORWARD_BYTES,
            keep_recent_tool_image_outputs: 1,
        }
    }

    pub const fn provider_relay() -> Self {
        Self {
            soft_trigger_bytes: DEFAULT_SOFT_TRIGGER_BYTES,
            target_bytes: DEFAULT_TARGET_BYTES,
            max_forward_bytes: RELAY_MAX_FORWARD_BYTES,
            keep_recent_tool_image_outputs: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PruneReport {
    pub before_bytes: usize,
    pub after_bytes: usize,
    pub pruned_images: usize,
    pub pruned_entries: usize,
    pub kept_images: usize,
}

pub fn payload_too_large_body(
    message: impl Into<String>,
    before_bytes: Option<usize>,
    after_bytes: Option<usize>,
    max_bytes: usize,
) -> Value {
    let message = message.into();
    let mut detail = json!({
        "type": "request_too_large",
        "code": "PAYLOAD_TOO_LARGE",
        "message": message,
        "maxBytes": max_bytes,
    });
    if let Some(before) = before_bytes {
        detail["beforeBytes"] = json!(before);
    }
    if let Some(after) = after_bytes {
        detail["afterBytes"] = json!(after);
    }
    json!({
        "type": "error",
        "code": "PAYLOAD_TOO_LARGE",
        "error": detail,
    })
}

pub fn format_mib(bytes: usize) -> String {
    format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// Fast-path guard + in-place pruning on an already-parsed JSON `Value` and its
/// serialized UTF-8 string `raw`.
///
/// Returns `Some(PruneReport)` when at least one tool-output image was omitted
/// and `raw` was updated. Does not parse or touch `body` when `raw.len()` is at
/// or below `policy.soft_trigger_bytes`.
pub fn prune_parsed_if_needed(
    protocol: Protocol,
    body: &mut Value,
    raw: &mut String,
    policy: PrunePolicy,
) -> Option<PruneReport> {
    let before_bytes = raw.len();
    if before_bytes <= policy.soft_trigger_bytes {
        return None;
    }
    let stats = prune_value_impl(
        protocol,
        body,
        before_bytes,
        policy.target_bytes,
        policy.max_forward_bytes,
        policy.keep_recent_tool_image_outputs,
        false,
    );
    if stats.pruned_images == 0 {
        return None;
    }
    *raw = body.to_string();
    Some(PruneReport {
        before_bytes,
        after_bytes: raw.len(),
        pruned_images: stats.pruned_images,
        pruned_entries: stats.pruned_entries,
        kept_images: stats.kept_images,
    })
}

/// Fast-path guard + pruning on raw JSON bytes (used by `provider_relay.rs`,
/// which otherwise avoids parsing JSON on non-official routes).
pub fn prune_bytes_if_needed(
    protocol: Protocol,
    bytes: &mut Vec<u8>,
    policy: PrunePolicy,
) -> Option<PruneReport> {
    let before_bytes = bytes.len();
    if before_bytes <= policy.soft_trigger_bytes {
        return None;
    }
    let mut parsed: Value = serde_json::from_slice(bytes).ok()?;
    let stats = prune_value_impl(
        protocol,
        &mut parsed,
        before_bytes,
        policy.target_bytes,
        policy.max_forward_bytes,
        policy.keep_recent_tool_image_outputs,
        false,
    );
    if stats.pruned_images == 0 {
        return None;
    }
    let encoded = serde_json::to_vec(&parsed).ok()?;
    let after_bytes = encoded.len();
    *bytes = encoded;
    Some(PruneReport {
        before_bytes,
        after_bytes,
        pruned_images: stats.pruned_images,
        pruned_entries: stats.pruned_entries,
        kept_images: stats.kept_images,
    })
}

/// Aggressive single-shot retry pruner invoked only after an upstream returns
/// HTTP 413. Attempts to drop older tool-output images down to
/// `AGGRESSIVE_413_TARGET_BYTES` (and, if nothing was pruned while keeping the
/// most recent tool output, allows omitting images in the newest tool output as
/// well).
pub fn prune_value_for_upstream_413(
    protocol: Protocol,
    body: &mut Value,
    raw: &mut String,
) -> Option<PruneReport> {
    let before_bytes = raw.len();
    let stats = prune_value_impl(
        protocol,
        body,
        before_bytes,
        AGGRESSIVE_413_TARGET_BYTES,
        AGGRESSIVE_413_TARGET_BYTES,
        1,
        true,
    );
    if stats.pruned_images == 0 {
        return None;
    }
    let encoded = body.to_string();
    if encoded.len() >= before_bytes {
        return None;
    }
    *raw = encoded;
    Some(PruneReport {
        before_bytes,
        after_bytes: raw.len(),
        pruned_images: stats.pruned_images,
        pruned_entries: stats.pruned_entries,
        kept_images: stats.kept_images,
    })
}

/// Byte-slice variant of `prune_value_for_upstream_413` for `provider_relay.rs`.
pub fn prune_bytes_for_upstream_413(
    protocol: Protocol,
    bytes: &mut Vec<u8>,
) -> Option<PruneReport> {
    let before_bytes = bytes.len();
    let mut parsed: Value = serde_json::from_slice(bytes).ok()?;
    let stats = prune_value_impl(
        protocol,
        &mut parsed,
        before_bytes,
        AGGRESSIVE_413_TARGET_BYTES,
        AGGRESSIVE_413_TARGET_BYTES,
        1,
        true,
    );
    if stats.pruned_images == 0 {
        return None;
    }
    let encoded = serde_json::to_vec(&parsed).ok()?;
    if encoded.len() >= before_bytes {
        return None;
    }
    let after_bytes = encoded.len();
    *bytes = encoded;
    Some(PruneReport {
        before_bytes,
        after_bytes,
        pruned_images: stats.pruned_images,
        pruned_entries: stats.pruned_entries,
        kept_images: stats.kept_images,
    })
}

#[derive(Default)]
struct PruneStats {
    pruned_images: usize,
    pruned_entries: usize,
    kept_images: usize,
}

fn approx_kb(serialized_bytes: usize) -> usize {
    serialized_bytes.max(1024).div_ceil(1024)
}

fn codex_placeholder(serialized_bytes: usize) -> Value {
    let kb = approx_kb(serialized_bytes);
    json!({
        "type": "input_text",
        "text": format!("[multicc: omitted earlier tool image (~{kb} KB) to keep request within payload limit]"),
    })
}

fn claude_placeholder(serialized_bytes: usize) -> Value {
    let kb = approx_kb(serialized_bytes);
    json!({
        "type": "text",
        "text": format!("[multicc: omitted earlier tool image (~{kb} KB) to keep request within payload limit]"),
    })
}

fn is_codex_tool_output_item(item: &Value) -> bool {
    matches!(
        item.get("type").and_then(Value::as_str),
        Some("function_call_output" | "custom_tool_call_output")
    )
}

pub fn is_codex_image_part(part: &Value) -> bool {
    let Some(obj) = part.as_object() else {
        return false;
    };
    if matches!(
        obj.get("type").and_then(Value::as_str),
        Some("input_image" | "image_url" | "image")
    ) {
        return true;
    }
    obj.contains_key("image_url")
}

fn is_claude_image_block(block: &Value) -> bool {
    block
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind == "image")
}

fn json_len(value: &Value) -> usize {
    serde_json::to_string(value).map_or(0, |s| s.len())
}

fn count_codex_output_images(output: &Value) -> usize {
    match output {
        Value::Array(items) => items.iter().filter(|p| is_codex_image_part(p)).count(),
        Value::String(text)
            if text.len() >= 16 * 1024
                && text.trim_start().starts_with('[')
                && (text.contains("\"input_image\"")
                    || text.contains("\"image_url\"")
                    || text.contains("data:image/")) =>
        {
            serde_json::from_str::<Vec<Value>>(text).map_or(0, |items| {
                items.iter().filter(|p| is_codex_image_part(p)).count()
            })
        }
        _ => 0,
    }
}

fn prune_codex_output_images(
    output: &mut Value,
    estimated_bytes: &mut usize,
    stop_at_bytes: usize,
    prune_whole_entry: bool,
) -> (usize, usize) {
    match output {
        Value::Array(items) => {
            let mut pruned = 0usize;
            let mut kept = 0usize;
            for part in items.iter_mut() {
                if !is_codex_image_part(part) {
                    continue;
                }
                if !prune_whole_entry && *estimated_bytes <= stop_at_bytes {
                    kept += 1;
                    continue;
                }
                let old_len = json_len(part);
                let placeholder = codex_placeholder(old_len);
                let new_len = json_len(&placeholder);
                *part = placeholder;
                *estimated_bytes = estimated_bytes.saturating_sub(old_len.saturating_sub(new_len));
                pruned += 1;
            }
            (pruned, kept)
        }
        Value::String(text) => {
            let Ok(mut items) = serde_json::from_str::<Vec<Value>>(text) else {
                return (0, 0);
            };
            let old_text_len = text.len();
            let mut pruned = 0usize;
            let mut kept = 0usize;
            for part in items.iter_mut() {
                if !is_codex_image_part(part) {
                    continue;
                }
                if !prune_whole_entry && *estimated_bytes <= stop_at_bytes {
                    kept += 1;
                    continue;
                }
                let old_len = json_len(part);
                let placeholder = codex_placeholder(old_len);
                let new_len = json_len(&placeholder);
                *part = placeholder;
                *estimated_bytes = estimated_bytes.saturating_sub(old_len.saturating_sub(new_len));
                pruned += 1;
            }
            if pruned > 0 {
                if let Ok(encoded) = serde_json::to_string(&items) {
                    let actual_saved = old_text_len.saturating_sub(encoded.len());
                    let _ = actual_saved;
                    *text = encoded;
                }
            }
            (pruned, kept)
        }
        _ => (0, 0),
    }
}

fn prune_value_impl(
    protocol: Protocol,
    body: &mut Value,
    before_bytes: usize,
    target_bytes: usize,
    max_allowed_bytes: usize,
    keep_recent: usize,
    force_shrink_at_least_one: bool,
) -> PruneStats {
    match protocol {
        Protocol::CodexResponses => prune_codex_value(
            body,
            before_bytes,
            target_bytes,
            max_allowed_bytes,
            keep_recent,
            force_shrink_at_least_one,
        ),
        Protocol::ClaudeMessages => prune_claude_value(
            body,
            before_bytes,
            target_bytes,
            max_allowed_bytes,
            keep_recent,
            force_shrink_at_least_one,
        ),
    }
}

fn prune_codex_value(
    body: &mut Value,
    before_bytes: usize,
    target_bytes: usize,
    max_allowed_bytes: usize,
    keep_recent: usize,
    force_shrink_at_least_one: bool,
) -> PruneStats {
    let Some(items) = body.get_mut("input").and_then(Value::as_array_mut) else {
        return PruneStats::default();
    };
    let mut entry_indices: Vec<(usize, usize)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        if !is_codex_tool_output_item(item) {
            continue;
        }
        let Some(output) = item.get("output") else {
            continue;
        };
        let count = count_codex_output_images(output);
        if count > 0 {
            entry_indices.push((idx, count));
        }
    }
    if entry_indices.is_empty() {
        return PruneStats::default();
    }

    let total_images: usize = entry_indices.iter().map(|(_, c)| *c).sum();
    let protected_start = entry_indices.len().saturating_sub(keep_recent);
    let mut estimated_bytes = before_bytes;
    let mut stats = PruneStats {
        pruned_images: 0,
        pruned_entries: 0,
        kept_images: total_images,
    };

    // Pass 1: prune oldest entries outside the protected tail until <= target_bytes.
    for &(idx, _) in &entry_indices[..protected_start] {
        let need_more = estimated_bytes > target_bytes
            || (force_shrink_at_least_one && stats.pruned_images == 0);
        if !need_more {
            break;
        }
        if let Some(output) = items[idx].get_mut("output") {
            let (pruned, _) =
                prune_codex_output_images(output, &mut estimated_bytes, target_bytes, true);
            if pruned > 0 {
                stats.pruned_images += pruned;
                stats.pruned_entries += 1;
                stats.kept_images = stats.kept_images.saturating_sub(pruned);
            }
        }
    }

    // Pass 2 (safety valve): if still above max_allowed_bytes (or upstream 413
    // forced shrink and Pass 1 couldn't drop anything), prune inside protected
    // entries image-by-image from oldest to newest until <= max_allowed_bytes.
    let still_over = estimated_bytes > max_allowed_bytes
        || (force_shrink_at_least_one && stats.pruned_images == 0);
    if still_over {
        let stop_target = if force_shrink_at_least_one && stats.pruned_images == 0 {
            0
        } else {
            max_allowed_bytes
        };
        for &(idx, _) in &entry_indices[protected_start..] {
            if estimated_bytes <= stop_target
                && !(force_shrink_at_least_one && stats.pruned_images == 0)
            {
                break;
            }
            if let Some(output) = items[idx].get_mut("output") {
                let (pruned, _) = prune_codex_output_images(
                    output,
                    &mut estimated_bytes,
                    stop_target,
                    false,
                );
                if pruned > 0 {
                    stats.pruned_images += pruned;
                    stats.pruned_entries += 1;
                    stats.kept_images = stats.kept_images.saturating_sub(pruned);
                }
            }
        }
    }

    stats
}

fn prune_claude_value(
    body: &mut Value,
    before_bytes: usize,
    target_bytes: usize,
    max_allowed_bytes: usize,
    keep_recent: usize,
    force_shrink_at_least_one: bool,
) -> PruneStats {
    let Some(messages) = body.get_mut("messages").and_then(Value::as_array_mut) else {
        return PruneStats::default();
    };
    // Collect (message_idx, block_idx, image_count) for every tool_result block
    // that contains at least one image block. Direct user-uploaded images on
    // `messages[].content` are intentionally never collected.
    let mut targets: Vec<(usize, usize, usize)> = Vec::new();
    for (m_idx, msg) in messages.iter().enumerate() {
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
            continue;
        };
        for (b_idx, block) in blocks.iter().enumerate() {
            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                continue;
            }
            let Some(inner) = block.get("content").and_then(Value::as_array) else {
                continue;
            };
            let count = inner.iter().filter(|b| is_claude_image_block(b)).count();
            if count > 0 {
                targets.push((m_idx, b_idx, count));
            }
        }
    }
    if targets.is_empty() {
        return PruneStats::default();
    }

    let total_images: usize = targets.iter().map(|(_, _, c)| *c).sum();
    let protected_start = targets.len().saturating_sub(keep_recent);
    let mut estimated_bytes = before_bytes;
    let mut stats = PruneStats {
        pruned_images: 0,
        pruned_entries: 0,
        kept_images: total_images,
    };

    let mut prune_target = |m_idx: usize,
                            b_idx: usize,
                            prune_whole_entry: bool,
                            stop_at: usize,
                            est: &mut usize,
                            st: &mut PruneStats| {
        let Some(inner) = messages[m_idx]
            .get_mut("content")
            .and_then(Value::as_array_mut)
            .and_then(|blocks| blocks.get_mut(b_idx))
            .and_then(|block| block.get_mut("content"))
            .and_then(Value::as_array_mut)
        else {
            return;
        };
        let mut pruned = 0usize;
        for part in inner.iter_mut() {
            if !is_claude_image_block(part) {
                continue;
            }
            if !prune_whole_entry && *est <= stop_at {
                continue;
            }
            let old_len = json_len(part);
            let placeholder = claude_placeholder(old_len);
            let new_len = json_len(&placeholder);
            *part = placeholder;
            *est = est.saturating_sub(old_len.saturating_sub(new_len));
            pruned += 1;
        }
        if pruned > 0 {
            st.pruned_images += pruned;
            st.pruned_entries += 1;
            st.kept_images = st.kept_images.saturating_sub(pruned);
        }
    };

    for &(m_idx, b_idx, _) in &targets[..protected_start] {
        let need_more = estimated_bytes > target_bytes
            || (force_shrink_at_least_one && stats.pruned_images == 0);
        if !need_more {
            break;
        }
        prune_target(
            m_idx,
            b_idx,
            true,
            target_bytes,
            &mut estimated_bytes,
            &mut stats,
        );
    }

    let still_over = estimated_bytes > max_allowed_bytes
        || (force_shrink_at_least_one && stats.pruned_images == 0);
    if still_over {
        let stop_target = if force_shrink_at_least_one && stats.pruned_images == 0 {
            0
        } else {
            max_allowed_bytes
        };
        for &(m_idx, b_idx, _) in &targets[protected_start..] {
            if estimated_bytes <= stop_target
                && !(force_shrink_at_least_one && stats.pruned_images == 0)
            {
                break;
            }
            prune_target(
                m_idx,
                b_idx,
                false,
                stop_target,
                &mut estimated_bytes,
                &mut stats,
            );
        }
    }

    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_data_url(size: usize) -> String {
        format!("data:image/png;base64,{}", "A".repeat(size))
    }

    #[test]
    fn codex_below_soft_trigger_takes_fast_path_untouched() {
        let mut body = json!({
            "model": "gpt-5.4",
            "input": [
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_1",
                    "output": [
                        {"type": "input_text", "text": "screenshot"},
                        {"type": "input_image", "image_url": fake_data_url(1024)}
                    ]
                }
            ]
        });
        let original_raw = body.to_string();
        let mut raw = original_raw.clone();
        let policy = PrunePolicy {
            soft_trigger_bytes: 100_000,
            target_bytes: 50_000,
            max_forward_bytes: 200_000,
            keep_recent_tool_image_outputs: 1,
        };
        assert!(prune_parsed_if_needed(Protocol::CodexResponses, &mut body, &mut raw, policy).is_none());
        assert_eq!(raw, original_raw);
    }

    #[test]
    fn codex_prunes_oldest_tool_images_preserves_recent_user_images_and_pairings() {
        let img = fake_data_url(4_000);
        let mut body = json!({
            "model": "gpt-5.4",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": [
                        {"type": "input_text", "text": "user attached image"},
                        {"type": "input_image", "image_url": img}
                    ]
                },
                {"type": "custom_tool_call", "call_id": "call_1", "name": "exec"},
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_1",
                    "output": [
                        {"type": "input_text", "text": "first tool text"},
                        {"type": "input_image", "image_url": img},
                        {"type": "input_image", "image_url": img}
                    ]
                },
                {"type": "function_call", "call_id": "call_2", "name": "browser"},
                {
                    "type": "function_call_output",
                    "call_id": "call_2",
                    "output": [
                        {"type": "input_text", "text": "second tool text"},
                        {"type": "input_image", "image_url": img}
                    ]
                },
                {"type": "custom_tool_call", "call_id": "call_3", "name": "exec"},
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_3",
                    "output": [
                        {"type": "input_text", "text": "latest tool text"},
                        {"type": "input_image", "image_url": img}
                    ]
                }
            ]
        });
        let mut raw = body.to_string();
        let policy = PrunePolicy {
            soft_trigger_bytes: 12_000,
            target_bytes: 9_500,
            max_forward_bytes: 18_000,
            keep_recent_tool_image_outputs: 1,
        };
        let report = prune_parsed_if_needed(Protocol::CodexResponses, &mut body, &mut raw, policy)
            .expect("should prune older tool images");
        assert_eq!(report.pruned_images, 3);
        assert_eq!(report.pruned_entries, 2);
        assert_eq!(report.kept_images, 1);
        assert!(report.after_bytes < report.before_bytes);

        // User-uploaded image must remain untouched.
        assert_eq!(body["input"][0]["content"][1]["type"], "input_image");
        // call_1 output images replaced, text & call_id preserved.
        assert_eq!(body["input"][2]["call_id"], "call_1");
        assert_eq!(body["input"][2]["output"][0]["text"], "first tool text");
        assert_eq!(body["input"][2]["output"][1]["type"], "input_text");
        assert!(body["input"][2]["output"][1]["text"]
            .as_str()
            .unwrap()
            .contains("omitted earlier tool image"));
        assert_eq!(body["input"][2]["output"][2]["type"], "input_text");
        // call_2 pruned too so we hit target_bytes.
        assert_eq!(body["input"][4]["output"][1]["type"], "input_text");
        // Latest tool output (call_3) kept intact.
        assert_eq!(body["input"][6]["call_id"], "call_3");
        assert_eq!(body["input"][6]["output"][1]["type"], "input_image");
    }

    #[test]
    fn claude_prunes_only_tool_result_images_and_keeps_user_images() {
        let b64 = "B".repeat(4_000);
        let mut body = json!({
            "model": "claude-sonnet-4-6",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {"type": "text", "text": "my photo"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_1",
                            "content": [
                                {"type": "text", "text": "old screenshot"},
                                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
                            ]
                        }
                    ]
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "toolu_2",
                            "content": [
                                {"type": "text", "text": "latest screenshot"},
                                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": b64}}
                            ]
                        }
                    ]
                }
            ]
        });
        let mut raw = body.to_string();
        let policy = PrunePolicy {
            soft_trigger_bytes: 10_000,
            target_bytes: 9_000,
            max_forward_bytes: 15_000,
            keep_recent_tool_image_outputs: 1,
        };
        let report = prune_parsed_if_needed(Protocol::ClaudeMessages, &mut body, &mut raw, policy)
            .expect("should prune older tool_result image");
        assert_eq!(report.pruned_images, 1);
        assert_eq!(report.kept_images, 1);
        // User direct upload preserved.
        assert_eq!(body["messages"][0]["content"][1]["type"], "image");
        // Old tool_result pruned, tool_use_id preserved.
        assert_eq!(body["messages"][1]["content"][0]["tool_use_id"], "toolu_1");
        assert_eq!(body["messages"][1]["content"][0]["content"][1]["type"], "text");
        // Latest tool_result preserved.
        assert_eq!(body["messages"][2]["content"][0]["content"][1]["type"], "image");
    }

    #[test]
    fn aggressive_413_prunes_even_newest_tool_image_when_only_one_exists() {
        let img = fake_data_url(5_000);
        let mut body = json!({
            "model": "gpt-5.4",
            "input": [
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_only",
                    "output": [
                        {"type": "input_text", "text": "only output"},
                        {"type": "input_image", "image_url": img}
                    ]
                }
            ]
        });
        let mut raw = body.to_string();
        let report =
            prune_value_for_upstream_413(Protocol::CodexResponses, &mut body, &mut raw)
                .expect("should strip newest tool image on upstream 413");
        assert_eq!(report.pruned_images, 1);
        assert_eq!(report.kept_images, 0);
        assert!(report.after_bytes < 1_000);
    }

    #[test]
    fn safety_valve_rescues_single_oversized_multi_image_tool_output() {
        let img = fake_data_url(5_000);
        let mut body = json!({
            "model": "gpt-5.4",
            "input": [
                {
                    "type": "custom_tool_call_output",
                    "call_id": "call_huge",
                    "output": [
                        {"type": "input_image", "image_url": img},
                        {"type": "input_image", "image_url": img},
                        {"type": "input_image", "image_url": img}
                    ]
                }
            ]
        });
        let mut raw = body.to_string();
        let policy = PrunePolicy {
            soft_trigger_bytes: 10_000,
            target_bytes: 6_000,
            max_forward_bytes: 8_000,
            keep_recent_tool_image_outputs: 1,
        };
        let report = prune_parsed_if_needed(Protocol::CodexResponses, &mut body, &mut raw, policy)
            .expect("safety valve should prune inside single huge tool output");
        assert_eq!(report.pruned_images, 2);
        assert_eq!(report.kept_images, 1);
        assert!(report.after_bytes <= 8_000);
        assert_eq!(body["input"][0]["output"][0]["type"], "input_text");
        assert_eq!(body["input"][0]["output"][1]["type"], "input_text");
        assert_eq!(body["input"][0]["output"][2]["type"], "input_image");
    }
}
