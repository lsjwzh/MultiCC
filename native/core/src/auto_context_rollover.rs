//! Cache-aligned automatic context rollover planner (Strategy A: idle
//! opportunistic rollover) and unified request-level context usage snapshots.
//!
//! Strategy A only triggers at the turn boundary when the next real message
//! arrives AND BOTH hold:
//! 1. The active native thread has been idle past the provider/CLI's prompt
//!    cache window (default: 65 min for Claude's 1h extended cache TTL, 90 min
//!    for Codex and other CLIs to protect observed 60-minute cache hits).
//! 2. The active native thread's last single-request context watermark (NOT
//!    the cumulative multi-tool-call turn sum) exceeds the minimum context
//!    threshold (default: 60,000 tokens).

use serde::{Deserialize, Serialize};

pub const DEFAULT_CLAUDE_IDLE_MINUTES: u64 = 65;
pub const DEFAULT_OTHER_IDLE_MINUTES: u64 = 90;
pub const DEFAULT_MIN_CONTEXT_TOKENS: u64 = 60_000;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RequestUsageSnapshot {
    pub fresh_input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub context_tokens: u64,
}

impl RequestUsageSnapshot {
    pub fn from_counts(
        fresh_input_tokens: u64,
        cache_read_tokens: u64,
        cache_write_tokens: u64,
        output_tokens: u64,
    ) -> Self {
        let context_tokens = fresh_input_tokens
            .saturating_add(cache_read_tokens)
            .saturating_add(cache_write_tokens);
        Self {
            fresh_input_tokens,
            cache_read_tokens,
            cache_write_tokens,
            output_tokens,
            context_tokens,
        }
    }

    pub fn cache_read_ratio(&self) -> f64 {
        if self.context_tokens == 0 {
            return 0.0;
        }
        self.cache_read_tokens as f64 / self.context_tokens as f64
    }
}

/// Request-level context watermark and cache telemetry captured at the end of a
/// completed turn for a single native thread.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LastContextUsage {
    pub cli: String,
    pub thread_id: String,
    pub at_ms: i64,
    pub request_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_request: Option<RequestUsageSnapshot>,
    pub last_request: RequestUsageSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdleRolloverConfig {
    pub enabled: bool,
    pub claude_idle_ms: u64,
    pub other_idle_ms: u64,
    pub min_context_tokens: u64,
}

impl Default for IdleRolloverConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            claude_idle_ms: DEFAULT_CLAUDE_IDLE_MINUTES * 60 * 1000,
            other_idle_ms: DEFAULT_OTHER_IDLE_MINUTES * 60 * 1000,
            min_context_tokens: DEFAULT_MIN_CONTEXT_TOKENS,
        }
    }
}

impl IdleRolloverConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::default();
        if let Ok(raw) = std::env::var("MULTICC_AUTO_IDLE_ROLLOVER") {
            let trimmed = raw.trim().to_ascii_lowercase();
            if matches!(trimmed.as_str(), "0" | "false" | "off" | "no") {
                cfg.enabled = false;
            } else if matches!(trimmed.as_str(), "1" | "true" | "on" | "yes") {
                cfg.enabled = true;
            }
        }
        if let Some(mins) = parse_env_u64("MULTICC_AUTO_IDLE_ROLLOVER_CLAUDE_MIN") {
            cfg.claude_idle_ms = mins.saturating_mul(60 * 1000);
        }
        if let Some(mins) = parse_env_u64("MULTICC_AUTO_IDLE_ROLLOVER_OTHER_MIN") {
            cfg.other_idle_ms = mins.saturating_mul(60 * 1000);
        }
        if let Some(tokens) = parse_env_u64("MULTICC_AUTO_IDLE_ROLLOVER_MIN_TOKENS") {
            cfg.min_context_tokens = tokens;
        }
        cfg
    }

    pub fn idle_threshold_ms_for_cli(&self, cli: &str) -> u64 {
        if cli == "claude" || cli.starts_with("claude-") {
            self.claude_idle_ms
        } else {
            self.other_idle_ms
        }
    }
}

fn parse_env_u64(key: &str) -> Option<u64> {
    std::env::var(key).ok()?.trim().parse::<u64>().ok()
}

#[derive(Debug, Clone)]
pub struct IdleRolloverInput {
    pub enabled_by_session: Option<bool>,
    pub session_idle_override_minutes: Option<u64>,
    pub session_min_tokens_override: Option<u64>,
    pub is_chat: bool,
    pub is_system_session: bool,
    pub is_supported_cli: bool,
    pub is_question_answer: bool,
    pub has_pending_handoff: bool,
    pub native_started: bool,
    pub cli: String,
    pub native_id: String,
    pub now_ms: i64,
    pub last_context_usage: Option<LastContextUsage>,
    pub fallback_last_activity_ms: Option<i64>,
    pub fallback_estimated_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdleRolloverDecision {
    Rotate {
        trigger: &'static str,
        idle_ms: u64,
        threshold_ms: u64,
        context_tokens: u64,
        min_context_tokens: u64,
    },
    Skip {
        reason: &'static str,
    },
}

/// Pure Strategy A evaluator. Performs no I/O and returns a deterministic,
/// machine-readable decision explaining why a session should rotate or skip.
pub fn evaluate_idle_rollover(
    input: &IdleRolloverInput,
    config: &IdleRolloverConfig,
) -> IdleRolloverDecision {
    let enabled = input.enabled_by_session.unwrap_or(config.enabled);
    if !enabled {
        return IdleRolloverDecision::Skip { reason: "disabled" };
    }
    if !input.is_chat {
        return IdleRolloverDecision::Skip { reason: "not_chat" };
    }
    if input.is_system_session {
        return IdleRolloverDecision::Skip {
            reason: "system_session",
        };
    }
    if !input.is_supported_cli {
        return IdleRolloverDecision::Skip {
            reason: "unsupported_cli",
        };
    }
    if input.is_question_answer {
        return IdleRolloverDecision::Skip {
            reason: "question_answer",
        };
    }
    if input.has_pending_handoff {
        return IdleRolloverDecision::Skip {
            reason: "pending_handoff",
        };
    }
    if !input.native_started || input.native_id.trim().is_empty() {
        return IdleRolloverDecision::Skip {
            reason: "thread_not_started",
        };
    }

    let (last_at_ms, context_tokens) = match &input.last_context_usage {
        Some(usage) => {
            if usage.cli != input.cli || usage.thread_id != input.native_id {
                return IdleRolloverDecision::Skip {
                    reason: "thread_mismatch",
                };
            }
            (usage.at_ms, usage.last_request.context_tokens)
        }
        None => match (
            input.fallback_last_activity_ms,
            input.fallback_estimated_tokens,
        ) {
            (Some(at_ms), Some(tokens)) => (at_ms, tokens),
            _ => {
                return IdleRolloverDecision::Skip {
                    reason: "no_context_metric",
                };
            }
        },
    };

    if input.now_ms <= last_at_ms {
        return IdleRolloverDecision::Skip {
            reason: "clock_skew",
        };
    }

    let min_context_tokens = input
        .session_min_tokens_override
        .unwrap_or(config.min_context_tokens);
    if context_tokens < min_context_tokens {
        return IdleRolloverDecision::Skip {
            reason: "context_below_threshold",
        };
    }

    let threshold_ms = input
        .session_idle_override_minutes
        .map(|mins| mins.saturating_mul(60 * 1000))
        .unwrap_or_else(|| config.idle_threshold_ms_for_cli(&input.cli));
    let idle_ms = (input.now_ms - last_at_ms) as u64;
    if idle_ms < threshold_ms {
        return IdleRolloverDecision::Skip {
            reason: "idle_below_threshold",
        };
    }

    IdleRolloverDecision::Rotate {
        trigger: "idle_cache_expired",
        idle_ms,
        threshold_ms,
        context_tokens,
        min_context_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60 * 1000;

    fn sample_input(
        cli: &str,
        thread_id: &str,
        idle_minutes: i64,
        context_tokens: u64,
    ) -> IdleRolloverInput {
        let now_ms = 1_800_000_000_000;
        let last_at = now_ms - idle_minutes * MIN;
        IdleRolloverInput {
            enabled_by_session: None,
            session_idle_override_minutes: None,
            session_min_tokens_override: None,
            is_chat: true,
            is_system_session: false,
            is_supported_cli: true,
            is_question_answer: false,
            has_pending_handoff: false,
            native_started: true,
            cli: cli.to_string(),
            native_id: thread_id.to_string(),
            now_ms,
            last_context_usage: Some(LastContextUsage {
                cli: cli.to_string(),
                thread_id: thread_id.to_string(),
                at_ms: last_at,
                request_count: 6,
                first_request: Some(RequestUsageSnapshot::from_counts(
                    500,
                    context_tokens - 500,
                    0,
                    200,
                )),
                last_request: RequestUsageSnapshot::from_counts(
                    1000,
                    context_tokens - 1000,
                    0,
                    400,
                ),
                model_context_window: Some(200_000),
                model: Some("test-model".to_string()),
            }),
            fallback_last_activity_ms: None,
            fallback_estimated_tokens: None,
        }
    }

    #[test]
    fn claude_respects_65m_extended_cache_ttl() {
        let cfg = IdleRolloverConfig::default();
        assert_eq!(
            evaluate_idle_rollover(&sample_input("claude", "u1", 64, 80_000), &cfg),
            IdleRolloverDecision::Skip {
                reason: "idle_below_threshold"
            }
        );
        assert_eq!(
            evaluate_idle_rollover(&sample_input("claude", "u1", 65, 80_000), &cfg),
            IdleRolloverDecision::Rotate {
                trigger: "idle_cache_expired",
                idle_ms: 65 * 60 * 1000,
                threshold_ms: 65 * 60 * 1000,
                context_tokens: 80_000,
                min_context_tokens: 60_000,
            }
        );
    }

    #[test]
    fn codex_protects_60m_hot_cache_and_rotates_after_90m_or_overnight() {
        let cfg = IdleRolloverConfig::default();
        // Real-world case from hourly cron logs: 104K context after 60m daytime gap
        // still hit Codex cache -> must NOT prematurely rotate!
        assert_eq!(
            evaluate_idle_rollover(&sample_input("codex", "thr_1", 60, 104_000), &cfg),
            IdleRolloverDecision::Skip {
                reason: "idle_below_threshold"
            }
        );
        assert_eq!(
            evaluate_idle_rollover(&sample_input("codex", "thr_1", 89, 104_000), &cfg),
            IdleRolloverDecision::Skip {
                reason: "idle_below_threshold"
            }
        );
        // Overnight 7h gap (420 min) or >= 90 min -> automatically rolls over!
        assert!(matches!(
            evaluate_idle_rollover(&sample_input("codex", "thr_1", 90, 104_000), &cfg),
            IdleRolloverDecision::Rotate {
                trigger: "idle_cache_expired",
                context_tokens: 104_000,
                ..
            }
        ));
        assert!(matches!(
            evaluate_idle_rollover(&sample_input("codex", "thr_1", 420, 104_000), &cfg),
            IdleRolloverDecision::Rotate {
                trigger: "idle_cache_expired",
                ..
            }
        ));
    }

    #[test]
    fn small_context_never_rotates_even_after_long_idle() {
        let cfg = IdleRolloverConfig::default();
        assert_eq!(
            evaluate_idle_rollover(&sample_input("claude", "u1", 600, 59_999), &cfg),
            IdleRolloverDecision::Skip {
                reason: "context_below_threshold"
            }
        );
        assert!(matches!(
            evaluate_idle_rollover(&sample_input("claude", "u1", 600, 60_000), &cfg),
            IdleRolloverDecision::Rotate { .. }
        ));
    }

    #[test]
    fn safety_gates_prevent_stale_mismatch_question_or_system_rollover() {
        let cfg = IdleRolloverConfig::default();

        // Stale thread metric mismatch
        let mut stale = sample_input("codex", "thr_new", 300, 120_000);
        stale.last_context_usage.as_mut().unwrap().thread_id = "thr_old".into();
        assert_eq!(
            evaluate_idle_rollover(&stale, &cfg),
            IdleRolloverDecision::Skip {
                reason: "thread_mismatch"
            }
        );

        // Stale CLI mismatch
        let mut wrong_cli = sample_input("claude", "u1", 300, 120_000);
        wrong_cli.last_context_usage.as_mut().unwrap().cli = "codex".into();
        assert_eq!(
            evaluate_idle_rollover(&wrong_cli, &cfg),
            IdleRolloverDecision::Skip {
                reason: "thread_mismatch"
            }
        );

        // Pending user-question answer must not rotate
        let mut q = sample_input("claude", "u1", 300, 120_000);
        q.is_question_answer = true;
        assert_eq!(
            evaluate_idle_rollover(&q, &cfg),
            IdleRolloverDecision::Skip {
                reason: "question_answer"
            }
        );

        // Existing pending handoff must not double-rotate
        let mut pending = sample_input("claude", "u1", 300, 120_000);
        pending.has_pending_handoff = true;
        assert_eq!(
            evaluate_idle_rollover(&pending, &cfg),
            IdleRolloverDecision::Skip {
                reason: "pending_handoff"
            }
        );

        // Fresh unstarted thread must not rotate
        let mut fresh = sample_input("claude", "u1", 300, 120_000);
        fresh.native_started = false;
        assert_eq!(
            evaluate_idle_rollover(&fresh, &cfg),
            IdleRolloverDecision::Skip {
                reason: "thread_not_started"
            }
        );

        // System session (aux/gateway) must not rotate
        let mut sys = sample_input("claude", "u1", 300, 120_000);
        sys.is_system_session = true;
        assert_eq!(
            evaluate_idle_rollover(&sys, &cfg),
            IdleRolloverDecision::Skip {
                reason: "system_session"
            }
        );

        // Clock skew (last_at in future) must not panic or rotate
        let mut skew = sample_input("claude", "u1", -10, 120_000);
        assert_eq!(
            evaluate_idle_rollover(&skew, &cfg),
            IdleRolloverDecision::Skip {
                reason: "clock_skew"
            }
        );

        // Per-session disable overrides global enable
        skew.now_ms += 200 * MIN;
        skew.enabled_by_session = Some(false);
        assert_eq!(
            evaluate_idle_rollover(&skew, &cfg),
            IdleRolloverDecision::Skip { reason: "disabled" }
        );

        // Per-session override can shorten idle threshold
        let mut custom = sample_input("codex", "thr_1", 30, 80_000);
        custom.session_idle_override_minutes = Some(30);
        assert!(matches!(
            evaluate_idle_rollover(&custom, &cfg),
            IdleRolloverDecision::Rotate {
                threshold_ms: 1_800_000,
                ..
            }
        ));
    }

    #[test]
    fn fallback_estimated_tokens_works_when_last_context_usage_absent() {
        let cfg = IdleRolloverConfig::default();
        let mut input = sample_input("claude", "u1", 120, 90_000);
        input.last_context_usage = None;
        assert_eq!(
            evaluate_idle_rollover(&input, &cfg),
            IdleRolloverDecision::Skip {
                reason: "no_context_metric"
            }
        );
        input.fallback_last_activity_ms = Some(input.now_ms - 120 * MIN);
        input.fallback_estimated_tokens = Some(90_000);
        assert!(matches!(
            evaluate_idle_rollover(&input, &cfg),
            IdleRolloverDecision::Rotate {
                context_tokens: 90_000,
                ..
            }
        ));
    }
}
