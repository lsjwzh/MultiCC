//! The pure policy of `src/chat/api-error-policy.js`: the category tables, the
//! envelope scanner, text classification and the retry decision.
//!
//! Values arrive through the lossless [`JsValue`] bridge, so `undefined`,
//! `null`, lone surrogates and non-decimal numbers keep their meaning. The few
//! host-defined dependencies (the provider classifier, the upstream extractor,
//! the rejection contract and `Date.parse`) are evaluated by the caller and
//! handed in; nothing here reaches back into the engine.
//!
//! Every regex keeps the JavaScript non-`u` semantics of the original: it runs
//! on the UTF-16 unit view of [`crate::js::regex`], `\s`, `\w`, `\d` are spelled
//! as their ECMAScript classes, `\b` is the ASCII word boundary, `.` excludes
//! all four line terminators, and `/i` folds ASCII letters only (without `u` a
//! JS regex never maps a non-ASCII character onto an ASCII one).

#[allow(unused_imports)]
use crate::js::regex::{from_unit_view, to_unit_view, SPACE, WORD};
#[allow(unused_imports)]
use crate::js::{
    is_js_whitespace, js_string_to_number, js_to_number, js_to_string, number_to_string, truthy,
    JsString, JsValue,
};
#[allow(unused_imports)]
use crate::redaction;
#[allow(unused_imports)]
use regex::Regex;
#[allow(unused_imports)]
use sha2::{Digest, Sha256};
#[allow(unused_imports)]
use std::sync::OnceLock;

mod classify;
mod envelope;
mod js_ops;
mod normalize;
mod patterns;
mod retry_decision;
mod retry_time;
#[cfg(test)]
mod tests;

pub use self::envelope::{
    claude_error_envelope, clean_stderr_tail, detect_error_envelope, envelope_source_for,
    is_error_only_text, is_known_harmless_stderr_line, is_pure_error_echo,
    split_trailing_error_envelope,
};
pub use self::js_ops::{
    facts, is_category, normalize_code, signatures_quoted, source_message, spread_clone,
};
pub use self::normalize::{
    is_trusted_source, normalize, normalize_outcome, prepare, rejection_input, sanitize_value,
    source_and_provider, NormalizeDeps, Outcome,
};
pub use self::patterns::{
    is_missing_native_session, is_session_id_in_use, no_session_regex, API_ERROR_SIGNATURES,
    CATEGORIES, ERROR_ONLY_PREFIX_SOURCE, TEXT_FALLBACK_NO_SESSION_SOURCE,
    TRAILING_ERROR_ENVELOPE_SOURCE,
};
pub use self::retry_decision::{decide, decide_outcome, metric_token, retry_notice};
pub use self::retry_time::{
    header_value, http_status_of, parse_reset, parse_retry_after, reset_after_from_text,
    retry_after_of,
};

#[allow(unused_imports)]
use self::classify::{
    agy_unspecified_not_found, code_family, model_entitlement_text, route_identity_number,
    route_identity_text, status_eq, status_in, status_number, structured_category,
    text_fallback_category, user_action,
};
#[allow(unused_imports)]
use self::envelope::{
    boundary_unit, envelope_content_allowed, envelope_entry, envelope_http_status, envelope_source,
    find_trailing_envelope_unit, is_error_only_text_js, is_quota_guard_json,
    is_trivial_error_affix, leading_http_error_status, looks_like_json_document,
    normalize_error_echo, peel_trailing_envelope_chain, seam_unit, sentence_punct,
    split_trailing_envelope_value, Chain,
};
#[allow(unused_imports)]
use self::js_ops::{
    code_in, get, is_empty_string, is_object, js_add, js_max, js_max_zero, js_min, js_object,
    js_round, nested_error, number_or_null, optional_number, optional_text, or_value, pick_nullish,
    pick_truthy, provider_or_claude, strict_string, string_or_empty, string_value, text_value,
    to_primitive, truthy_opt, truthy_value, whitespace_pattern,
};
#[allow(unused_imports)]
use self::normalize::{
    diagnosis_of, nullish_kind, presentation_field, request_digest, text_entitlement_rejection,
};
#[allow(unused_imports)]
use self::patterns::{
    any_match, compile, compiled, first_captures, pattern, AUTH_CODES, BILLING_CODES,
    CLAUDE_ERROR_ENVELOPE_CODES, CONFIG_CODES, CONTEXT_CODES, ENVELOPE_STATUS_SOURCE,
    HARMLESS_STDERR_LINE_SOURCES, HOST_STOP_LABELS, MAX_PARSED_RESET_MS,
    MAX_TRAILING_ENVELOPE_CHAIN, MODEL_ENTITLEMENT, NETWORK_CODES, NON_PROVIDER_SOURCES,
    PROVIDER_TRANSIENT_CODES, QUOTA_EXHAUSTION, QUOTA_GUARD_CODE_SOURCE, QUOTA_GUARD_ERROR_SOURCE,
    RATE_CODES, RESET_AT_TEXT_SOURCE, RESET_IN_TEXT_SOURCE, RESET_IN_ZH_TEXT_SOURCE, RESET_UNIT_MS,
    RETRYABLE, SDK_STARTUP_FAILURE_LABELS, STRONG_HEAD_SOURCES,
    TEXT_FALLBACK_AGY_NO_CONVERSATION_SOURCE, TEXT_FALLBACK_AUTH_SOURCE,
    TEXT_FALLBACK_CANCEL_SOURCE, TEXT_FALLBACK_CODEX_NO_ROLLOUT_SOURCE,
    TEXT_FALLBACK_CONFIG_SOURCE, TEXT_FALLBACK_CONTEXT_SOURCE,
    TEXT_FALLBACK_INVALID_SESSION_SOURCE, TEXT_FALLBACK_INVALID_SOURCE,
    TEXT_FALLBACK_NETWORK_SOURCE, TEXT_FALLBACK_RATE_SOURCE, TEXT_FALLBACK_SESSION_BUSY_SOURCE,
    TEXT_FALLBACK_TIMEOUT_SOURCE, TEXT_FALLBACK_TOOL_SOURCE, TEXT_FALLBACK_TRANSIENT_SOURCE,
    TIMEOUT_CODES, TOOL_CODES, TRAILING_ENVELOPE_HEAD_SOURCE, TRAILING_ENVELOPE_MAX_CONTENT,
    TRAILING_ENVELOPE_TAIL_WINDOW, TRUSTED_TEXT_SOURCES,
};
#[allow(unused_imports)]
use self::retry_decision::{
    cat, cli_retried_rate_limit, decide_rest, ends_with_sentence_punct, fail_fast,
    is_lane_process_failure, jstr, label_for, max_attempts_for, reset_wait_label, wait_reset,
    with_max_attempts, LANE_PROCESS_FAILURE_MARKERS,
};
