//! Unattended mode — the pure decision kernel behind `src/unattended/`.
//!
//! Unattended mode replaces Goal mode: after every finished turn (classify
//! letter D or W) an Aux model is asked whether the goal was reached. This
//! module owns everything that must not drift between the HTTP surface, the
//! supervisor loop and the persisted `record.unattended` state:
//!   * [`normalize_config`] — goal/criteria/maxDurationMinutes caps and defaults;
//!   * [`clamp_duration`], [`arm_deadline`], [`deadline_expired`] — the pure
//!     wall-clock supervision math (the round budget no longer exists; `rounds`
//!     is an informational counter only);
//!   * [`build_verdict_prompt`] — the verdict prompt, including the *exact*
//!     definition of "a human is really required";
//!   * [`parse_verdict`] — tolerant JSON extraction (code fences, prose), never
//!     panics and always returns a JSON envelope;
//!   * [`decide`] — the next state/action: stall (same normalized instruction
//!     three times), consecutive Aux failures (two → `error`), history cap and
//!     string caps.
//!
//! All entry points take and return JSON strings because the addon exposes them
//! as plain napi functions (`unattendedNormalizeConfig`, ...); `serde_json` is
//! built with `preserve_order`, so the canonical field order of the persisted
//! state survives the round trip.

#[allow(unused_imports)]
use crate::js::{js_trim, utf16_truncate};
#[allow(unused_imports)]
use serde_json::{json, Map, Value};

mod config;
mod fault_recovery;
mod state_machine;
#[cfg(test)]
mod tests;
mod verdict_prompt;

pub use self::config::{
    arm_deadline, clamp_duration, deadline_expired, normalize_config, strip_tag, AUX_FAILURE_LIMIT,
    CAPACITY_FAULT_CATEGORIES, EXPIRY_CLAMP_MS, FAULT_BACKOFF_MS, FAULT_FIFO_GRACE_MS, HISTORY_MAX,
    MAX_CRITERIA, MAX_CRITERION_CHARS, MAX_DURATION_DEFAULT, MAX_DURATION_LIMIT, MAX_DURATION_MIN,
    MAX_GOAL_CHARS, MS_PER_MINUTE, NON_RECOVERABLE_FAULT_CATEGORIES, STALL_LIMIT, STATUSES,
    UNATTENDED_TAG, VERDICTS,
};
pub use self::fault_recovery::{
    boot_recover, decide_clear, decide_fault, delivery_retry_decision, fault_instruction,
};
pub use self::state_machine::{decide, decide_turn_end, defer_evaluation, select_queued};
pub use self::verdict_prompt::{build_verdict_prompt, parse_verdict};

#[allow(unused_imports)]
use self::config::{
    clamp_duration_minutes, clamp_text, clean_text, field, int_value, normalized_instruction,
    parse_verdict_from_value, u32_value, value_text, BACKLOG_RECHECK_MAX_ATTEMPTS,
    BACKLOG_RECHECK_MS, FAULT_INSTRUCTION, MAX_ANSWER_CHARS, MAX_HUMAN_REASON_CHARS,
    MAX_INSTRUCTION_CHARS, MAX_LAST_OUTPUT_CHARS, MAX_PENDING_OPTIONS, MAX_PENDING_OPTION_CHARS,
    MAX_PROMPT_HISTORY, MAX_REASON_CHARS, MAX_RECENT_MESSAGES, MAX_RECENT_MESSAGE_CHARS,
};
#[allow(unused_imports)]
use self::fault_recovery::{
    fault_backoff_ms, fault_category_is, fault_decision, fault_state, non_recoverable_message,
    number_value,
};
#[allow(unused_imports)]
use self::state_machine::{
    build_state, capped_history, copy_history, decide_inner, is_host_cancel, is_user_cancel,
    none_envelope, pause_decision, pause_state, priority_verdict, recovery_required, settle_state,
    state_text, unwrap_verdict, user_pause_by, with_turn_end_decision, with_turn_end_id,
    StallCounts, HOST_CANCEL_SOURCES, USER_CANCEL_SOURCES, USER_INPUT_SOURCES,
};
#[allow(unused_imports)]
use self::verdict_prompt::{
    append_history, append_pending_question, append_recent, extract_object,
};
