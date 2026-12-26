//! Canonical gateway prompt assembly, per-native-thread deduplication overlay,
//! and request-level context usage extraction.
//!
//! Extracted from `ws_chat_native::prepare_turn` / `finish` so both production
//! code and unit tests execute the exact same assembly contract across all 12
//! supported CLIs.

use multicc_core::{
    auto_context_rollover::{LastContextUsage, RequestUsageSnapshot},
    host_prompts,
    js::{self, JsValue as V},
    prompt_ledger::{self, PendingLedgerUpdate, ThreadPromptLedger},
};
use serde_json::Value;

use super::{store, usage};

/// Result of composing the CLI-channel-specific static/first-turn instructions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelPrompts {
    /// Passed via native append-system-prompt (`initialize.appendSystemPrompt`
    /// for Claude, `--append-system-prompt` for Qoder/Codebuddy/Pi).
    pub system_prompt_append: Option<String>,
    /// Prepended to the user prompt ONLY on the first turn of a fresh native
    /// thread for CLIs without a safe additive system-prompt channel (Codex,
    /// Agy, OpenCode, Grok, ZCode, Kimi, DSH, CommandCode).
    pub first_turn_prefix: String,
}

pub fn is_system_session(record: &V) -> bool {
    matches!(store::text(record, "type").as_str(), "aux" | "gateway")
}

/// Whether `cli` accepts an additive native system-prompt channel rather than
/// prepending efficiency/role instructions to the first-turn user message.
pub fn uses_native_append_system_prompt(cli: &str) -> bool {
    let normalized = cli.trim().to_ascii_lowercase();
    matches!(normalized.as_str(), "claude" | "claude-exp")
        || super::cli_runner::uses_append_system_prompt_cli(&normalized)
}

/// Assemble the execution-efficiency + role prompt for any of the 12 CLIs.
///
/// - Group A (`claude`, `claude-exp`, `qoder`, `codebuddy`, `pi`): puts
///   `role_prompt` + `EXECUTION_EFFICIENCY` in `system_prompt_append`; leaves
///   `first_turn_prefix` empty so user messages stay clean and cache-stable.
/// - Group B/C (`codex`, `agy`, `opencode`, `grok`, `zcode`, `kimi`, `dsh`,
///   `commandcode`): puts `EXECUTION_EFFICIENCY` + `[Role prompt]` into
///   `first_turn_prefix` ONLY when `is_first_turn == true`, never overwriting
///   Codex's `config.toml` `developer_instructions` and never mutating cached
///   prefixes on resumed turns.
/// - System sessions (`aux`, `gateway`): omit `EXECUTION_EFFICIENCY`.
pub fn assemble_channel_prompts(
    cli: &str,
    is_first_turn: bool,
    role_prompt: Option<&str>,
    system_session: bool,
) -> ChannelPrompts {
    let include_efficiency = !system_session;
    if uses_native_append_system_prompt(cli) {
        ChannelPrompts {
            system_prompt_append: host_prompts::compose_system_prompt(
                role_prompt,
                include_efficiency,
            ),
            first_turn_prefix: String::new(),
        }
    } else if is_first_turn {
        ChannelPrompts {
            system_prompt_append: None,
            first_turn_prefix: host_prompts::compose_first_turn_prefix(
                role_prompt,
                include_efficiency,
            ),
        }
    } else {
        ChannelPrompts {
            system_prompt_append: None,
            first_turn_prefix: String::new(),
        }
    }
}

pub fn load_ledger(record: &V) -> Option<ThreadPromptLedger> {
    let raw = record.get("nativePromptLedger")?;
    if raw.is_nullish() {
        return None;
    }
    serde_json::from_value(js::to_serde(raw)).ok()
}

pub fn load_last_context_usage(record: &V) -> Option<LastContextUsage> {
    let raw = record.get("lastContextUsage")?;
    if raw.is_nullish() {
        return None;
    }
    serde_json::from_value(js::to_serde(raw)).ok()
}

/// Append deduplicated `[AutoCommit status]` and `[Curated Memory]` overlays to
/// `reference_seed` and return the `PendingLedgerUpdate` to be committed ONLY
/// if the turn completes successfully.
pub fn apply_turn_dedup_overlays(
    reference_seed: &mut String,
    effective_ledger: Option<&ThreadPromptLedger>,
    system_session: bool,
    auto_commit_on: bool,
    curated_memory_lines: &[String],
) -> PendingLedgerUpdate {
    let auto_sel =
        prompt_ledger::select_auto_commit_prompt(effective_ledger, system_session, auto_commit_on);
    if !auto_sel.text.is_empty() {
        reference_seed.push_str(auto_sel.text);
    }

    let (curated_block, delivered_memory_hashes) = if system_session {
        (None, Vec::new())
    } else {
        prompt_ledger::filter_curated_memory_lines(effective_ledger, curated_memory_lines)
    };
    if let Some(block) = curated_block {
        if !reference_seed.is_empty() && !reference_seed.ends_with('\n') {
            reference_seed.push('\n');
        }
        reference_seed.push_str(&block);
        reference_seed.push_str("\n\n");
    }

    PendingLedgerUpdate {
        auto_commit_explained: auto_sel.next_explained,
        last_auto_commit: auto_sel.next_state,
        delivered_memory_hashes,
    }
}

/// Extract unified request-level context usage from either Claude's
/// `ObservedRoles` stream tracker or provider/CLI `event_usage` JSON (Codex,
/// AGY, OpenCode, etc.).
pub fn extract_last_context_usage(
    cli: &str,
    thread_id: &str,
    at_ms: i64,
    observed_roles: &usage::ObservedRoles,
    event_usage: &Value,
    model_hint: Option<&str>,
) -> Option<LastContextUsage> {
    if thread_id.trim().is_empty() {
        return None;
    }
    let window = event_usage
        .get("model_context_window")
        .or_else(|| event_usage.get("context_window"))
        .and_then(Value::as_u64);

    if let Some(mut metrics) = observed_roles.request_metrics(cli, thread_id, at_ms, window) {
        if metrics.model.is_none() {
            metrics.model = model_hint.map(str::to_owned);
        }
        return Some(metrics);
    }

    if let Some(last_raw) = event_usage.get("last_request_usage") {
        if let Ok(last_request) = serde_json::from_value::<RequestUsageSnapshot>(last_raw.clone()) {
            if last_request.context_tokens > 0 || last_request.output_tokens > 0 {
                let first_request = event_usage
                    .get("first_request_usage")
                    .and_then(|v| serde_json::from_value::<RequestUsageSnapshot>(v.clone()).ok());
                let request_count = event_usage
                    .get("request_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .max(1) as u32;
                return Some(LastContextUsage {
                    cli: cli.to_owned(),
                    thread_id: thread_id.to_owned(),
                    at_ms,
                    request_count,
                    first_request,
                    last_request,
                    model_context_window: window,
                    model: model_hint.map(str::to_owned),
                });
            }
        }
    }

    // Fallback for CLIs that report a single-request `context_tokens` watermark
    // directly (AGY, OpenCode).
    if let Some(context_tokens) = event_usage
        .get("context_tokens")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
    {
        let fresh = event_usage
            .get("context_input_tokens")
            .or_else(|| event_usage.get("input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_read = event_usage
            .get("cache_read_input_tokens")
            .or_else(|| event_usage.get("cached_input_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cache_write = event_usage
            .get("cache_creation_input_tokens")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let output = event_usage
            .get("context_output_tokens")
            .or_else(|| event_usage.get("output_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let request_count = event_usage
            .get("request_count")
            .and_then(Value::as_u64)
            .unwrap_or(1)
            .max(1) as u32;
        return Some(LastContextUsage {
            cli: cli.to_owned(),
            thread_id: thread_id.to_owned(),
            at_ms,
            request_count,
            first_request: None,
            last_request: RequestUsageSnapshot {
                fresh_input_tokens: fresh.min(context_tokens),
                cache_read_tokens: cache_read.min(context_tokens),
                cache_write_tokens: cache_write.min(context_tokens),
                output_tokens: output,
                context_tokens,
            },
            model_context_window: window,
            model: model_hint.map(str::to_owned),
        });
    }

    None
}

/// Compute the next persisted `ThreadPromptLedger` after a completed turn.
/// Resets the ledger to `None` if native compaction was observed on the same
/// native thread so the following turn re-delivers curated memories and rules.
pub fn finalize_turn_ledger(
    prev_record: &V,
    cli: &str,
    thread_id: &str,
    pending_update: Option<&PendingLedgerUpdate>,
    new_usage: Option<&LastContextUsage>,
) -> (Option<ThreadPromptLedger>, bool) {
    let prev_usage = load_last_context_usage(prev_record);
    let compacted = match (prev_usage.as_ref(), new_usage) {
        (Some(prev), Some(next)) if prev.cli == next.cli && prev.thread_id == next.thread_id => {
            prompt_ledger::should_reset_on_compaction(
                prev.last_request.context_tokens,
                next.last_request.context_tokens,
            )
        }
        _ => false,
    };

    if compacted {
        return (None, true);
    }

    let prev_ledger = load_ledger(prev_record);
    let next_ledger = match pending_update {
        Some(update) => prompt_ledger::commit_update(prev_ledger.as_ref(), cli, thread_id, update),
        None => prev_ledger,
    };
    (next_ledger, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use multicc_core::host_prompts::EXECUTION_EFFICIENCY_MARKER;
    use multicc_core::message_composer::{AUTO_OFF, AUTO_OFF_COMPACT, AUTO_ON, AUTO_ON_COMPACT};
    use serde_json::json;

    #[test]
    fn all_12_clis_receive_execution_efficiency_via_designated_channel_without_cache_busting() {
        let group_a = [
            "claude",
            "claude-exp",
            "qoder",
            "codebuddy",
            "pi",
            "builtin",
        ];
        let group_bc = [
            "codex",
            "agy",
            "opencode",
            "grok",
            "zcode",
            "kimi",
            "dsh",
            "commandcode",
        ];

        for cli in group_a {
            let t1 = assemble_channel_prompts(cli, true, Some("Custom role"), false);
            let sys = t1
                .system_prompt_append
                .as_deref()
                .expect("Group A must populate system_prompt_append");
            assert!(
                sys.contains(EXECUTION_EFFICIENCY_MARKER),
                "{cli} missing EXECUTION_EFFICIENCY in system_prompt_append"
            );
            assert!(
                sys.contains("Custom role"),
                "{cli} dropped rolePrompt in system_prompt_append"
            );
            assert!(
                t1.first_turn_prefix.is_empty(),
                "{cli} must not prepend to user prompt"
            );

            // Turn 2 produces identical stable system prompt -> zero cache busting.
            let t2 = assemble_channel_prompts(cli, false, Some("Custom role"), false);
            assert_eq!(t2.system_prompt_append, t1.system_prompt_append);
            assert!(t2.first_turn_prefix.is_empty());
        }

        for cli in group_bc {
            let t1 = assemble_channel_prompts(cli, true, Some("Custom role"), false);
            assert!(
                t1.system_prompt_append.is_none(),
                "{cli} must not set system_prompt_append"
            );
            assert!(
                t1.first_turn_prefix.contains(EXECUTION_EFFICIENCY_MARKER),
                "{cli} missing EXECUTION_EFFICIENCY on Turn 1"
            );
            assert!(
                t1.first_turn_prefix
                    .contains("[Role prompt]\nCustom role\n[End of role prompt]"),
                "{cli} missing [Role prompt] on Turn 1"
            );

            // Turn 2 (resumed thread) must be empty -> zero cache busting, zero duplication!
            let t2 = assemble_channel_prompts(cli, false, Some("Custom role"), false);
            assert!(t2.system_prompt_append.is_none());
            assert!(
                t2.first_turn_prefix.is_empty(),
                "{cli} must not re-inject first_turn_prefix on Turn 2"
            );
        }
    }

    #[test]
    fn system_sessions_never_receive_efficiency_or_autocommit_or_curated_memory() {
        for cli in ["claude", "codex", "agy", "qoder"] {
            let ch = assemble_channel_prompts(cli, true, Some("Aux classifier"), true);
            if let Some(sys) = ch.system_prompt_append {
                assert!(!sys.contains(EXECUTION_EFFICIENCY_MARKER));
                assert_eq!(sys, "Aux classifier");
            }
            assert!(!ch.first_turn_prefix.contains(EXECUTION_EFFICIENCY_MARKER));
        }
        let mut seed = String::new();
        let update = apply_turn_dedup_overlays(
            &mut seed,
            None,
            true,
            true,
            &["- (shared · MEMORY.md) rule".into()],
        );
        assert!(seed.is_empty());
        assert!(update.delivered_memory_hashes.is_empty());
        assert_eq!(update.last_auto_commit, None);
    }

    #[test]
    fn multi_turn_overlay_deduplicates_memories_and_handles_autocommit_toggle_and_compaction() {
        let m1 = "- (shared · MEMORY.md) Never auto restart.".to_string();
        let m2 = "- (project · MEMORY.md) Rust default backend.".to_string();

        // Turn 1: fresh thread -> full AUTO_ON + m1.
        let mut seed1 = String::new();
        let u1 =
            apply_turn_dedup_overlays(&mut seed1, None, false, true, std::slice::from_ref(&m1));
        assert!(seed1.contains(AUTO_ON));
        assert!(seed1.contains(&m1));

        // Commit Turn 1 into record.
        let mut record = js::from_serde(&json!({ "cli": "claude", "cliSessionId": "u1" }));
        let (ledger1, compacted1) = finalize_turn_ledger(&record, "claude", "u1", Some(&u1), None);
        assert!(!compacted1);
        let ledger1 = ledger1.expect("ledger1");
        multicc_core::quota_guard::set(
            &mut record,
            "nativePromptLedger",
            js::from_serde(&json!(ledger1)),
        );

        // Turn 2: same thread, AutoCommit still ON, same m1 -> compact ON, NO curated memory!
        let stored2 = load_ledger(&record);
        let eff2 = prompt_ledger::effective_ledger(stored2.as_ref(), "claude", "u1", true);
        let mut seed2 = String::new();
        let u2 =
            apply_turn_dedup_overlays(&mut seed2, eff2, false, true, std::slice::from_ref(&m1));
        assert_eq!(seed2, AUTO_ON_COMPACT);
        assert!(!seed2.contains("[Curated Memory]"));

        // Turn 3: AutoCommit toggled OFF, m1 + new m2 -> full AUTO_OFF + ONLY m2!
        let mut seed3 = String::new();
        let u3 =
            apply_turn_dedup_overlays(&mut seed3, eff2, false, false, &[m1.clone(), m2.clone()]);
        assert!(seed3.contains(AUTO_OFF));
        assert!(!seed3.contains(&m1));
        assert!(seed3.contains(&m2));

        // Commit Turn 3, verify Turn 4 steady OFF emits AUTO_OFF_COMPACT.
        let (ledger3, _) = finalize_turn_ledger(&record, "claude", "u1", Some(&u3), None);
        multicc_core::quota_guard::set(
            &mut record,
            "nativePromptLedger",
            js::from_serde(&json!(ledger3.unwrap())),
        );
        let stored4 = load_ledger(&record);
        let eff4 = prompt_ledger::effective_ledger(stored4.as_ref(), "claude", "u1", true);
        let mut seed4 = String::new();
        let _ =
            apply_turn_dedup_overlays(&mut seed4, eff4, false, false, &[m1.clone(), m2.clone()]);
        assert_eq!(seed4, AUTO_OFF_COMPACT);

        // Native compaction on same thread (120K -> 40K) resets ledger!
        let prev_usage = LastContextUsage {
            cli: "claude".into(),
            thread_id: "u1".into(),
            at_ms: 1000,
            request_count: 3,
            first_request: None,
            last_request: RequestUsageSnapshot::from_counts(500, 119_500, 0, 200),
            model_context_window: Some(200_000),
            model: None,
        };
        let next_usage = LastContextUsage {
            cli: "claude".into(),
            thread_id: "u1".into(),
            at_ms: 2000,
            request_count: 1,
            first_request: None,
            last_request: RequestUsageSnapshot::from_counts(40_000, 0, 0, 200),
            model_context_window: Some(200_000),
            model: None,
        };
        multicc_core::quota_guard::set(
            &mut record,
            "lastContextUsage",
            js::from_serde(&json!(prev_usage)),
        );
        let (after_compact, compacted) =
            finalize_turn_ledger(&record, "claude", "u1", Some(&u2), Some(&next_usage));
        assert!(compacted);
        assert!(after_compact.is_none());
    }

    #[test]
    fn observed_roles_captures_claude_per_request_watermark_separately_from_subagents() {
        let mut roles = usage::ObservedRoles::default();
        // Main request 1 (40K context, cold write)
        roles.observe(&json!({
            "type": "assistant",
            "message": {
                "id": "msg_1",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 2000,
                    "cache_read_input_tokens": 30000,
                    "cache_creation_input_tokens": 8000,
                    "output_tokens": 500
                }
            }
        }));
        // Sub-agent request (should NOT pollute main watermark!)
        roles.observe(&json!({
            "type": "assistant",
            "parent_tool_use_id": "toolu_sub_1",
            "message": {
                "id": "msg_sub_1",
                "model": "claude-haiku-4-5",
                "usage": {
                    "input_tokens": 5000,
                    "cache_read_input_tokens": 1000,
                    "cache_creation_input_tokens": 0,
                    "output_tokens": 200
                }
            }
        }));
        // Main request 2 (streaming update for msg_2, then final for msg_2: 75K context)
        roles.observe(&json!({
            "type": "assistant",
            "message": {
                "id": "msg_2",
                "model": "claude-sonnet-4-6",
                "usage": {
                    "input_tokens": 1000,
                    "cache_read_input_tokens": 74000,
                    "cache_creation_input_tokens": 0,
                    "output_tokens": 900
                }
            }
        }));

        let metrics = extract_last_context_usage(
            "claude",
            "uuid-1",
            1_700_000_000_000,
            &roles,
            &json!({"model_context_window": 200_000}),
            None,
        )
        .expect("claude metrics");
        assert_eq!(metrics.request_count, 2);
        assert_eq!(
            metrics.first_request.as_ref().unwrap().context_tokens,
            40_000
        );
        assert_eq!(metrics.last_request.context_tokens, 75_000);
        assert_eq!(metrics.last_request.cache_read_tokens, 74_000);
        assert_eq!(metrics.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(metrics.model_context_window, Some(200_000));
    }

    #[test]
    fn extract_last_context_usage_reads_codex_and_agy_watermarks() {
        let roles = usage::ObservedRoles::default();
        // Codex completion usage (6 requests summing to 626K, last request 104K)
        let codex_usage = json!({
            "input_tokens": 3700,
            "cache_read_input_tokens": 622_300,
            "output_tokens": 2400,
            "total_tokens": 628_400,
            "context_tokens": 104_000,
            "request_count": 6,
            "model_context_window": 258_400,
            "first_request_usage": {
                "freshInputTokens": 600,
                "cacheReadTokens": 102_000,
                "cacheWriteTokens": 0,
                "outputTokens": 300,
                "contextTokens": 102_600
            },
            "last_request_usage": {
                "freshInputTokens": 500,
                "cacheReadTokens": 103_500,
                "cacheWriteTokens": 0,
                "outputTokens": 400,
                "contextTokens": 104_000
            }
        });
        let m = extract_last_context_usage(
            "codex",
            "thr_1",
            1_700_000_000_000,
            &roles,
            &codex_usage,
            Some("gpt-5.4"),
        )
        .expect("codex metrics");
        assert_eq!(m.request_count, 6);
        assert_eq!(m.last_request.context_tokens, 104_000);
        assert_eq!(m.first_request.as_ref().unwrap().context_tokens, 102_600);
        assert_eq!(m.model_context_window, Some(258_400));

        // AGY fallback (only emits context_tokens)
        let agy_usage = json!({
            "input_tokens": 1200,
            "cache_read_input_tokens": 68_000,
            "output_tokens": 800,
            "context_tokens": 69_200
        });
        let agy_m = extract_last_context_usage(
            "agy",
            "conv_1",
            1_700_000_000_000,
            &roles,
            &agy_usage,
            None,
        )
        .expect("agy metrics");
        assert_eq!(agy_m.last_request.context_tokens, 69_200);
    }
}
