//! The persisted Auto Provider selection contract — one implementation, here.
//!
//! `src/providers/auto-provider-config.js` used to own every rule in this file.
//! It is now a thin bridge: it asks a caller's provider registry the questions
//! this module cannot ask (it never does I/O), and hands the answers back as
//! data. Everything else — the constants, the regular expressions, the error
//! text and codes, the key order of every returned DTO — lives here.
//!
//! Two kinds of cross-module facts are passed in, never restated:
//!
//! * the Jev gateway table ([`Facts::from_value`]): which gateways exist, their
//!   endpoint/model/vault entry, the default and the `custom` rules;
//! * the native-line namespaces (`opencode-native:` and `<cli>-native:`): their
//!   prefix/suffix, the lanes that own one, and the id/model patterns.
//!
//! The provider registry (`listProviders`, `appTypeForCli`, …) is a set of
//! JavaScript callbacks. The bridge invokes them; this module drives *which*
//! ones it invokes, in the original order and exactly as often, through a
//! small deferred-probe protocol:
//!
//! 1. the caller sends a request with `answers: []`;
//! 2. the reply is `{"probe": {"index": n, "kind": …}}` when a callback is
//!    needed — the caller runs it and re-sends the same request with the
//!    answer appended;
//! 3. once every needed answer is present the reply is `{"result": …}`.
//!
//! Re-running the deterministic validation with the already-collected answers
//! replays the same decisions, so the callback sequence is byte-for-byte the
//! one the old inline implementation produced (down to short-circuiting and
//! call counts). This module itself stays pure: no I/O, no closures over host
//! state.
//!
//! Every public entry point takes and returns a JSON string:
//! `validate_provider_selection`, `provider_selection_dto`,
//! `normalize_stored_provider_selection`, `primary_provider_candidate`,
//! `selection_clis`, `catalog_app_types`, `protocol_of`, `trust_domain_of`,
//! `custom_endpoint_error`, `validate_routing_target`, `jev_target`.
//!
//! Requests are parsed leniently ([`crate::json_lenient`]): the JS bridge
//! `JSON.stringify`s whatever it was handed, and a lone surrogate (a sliced
//! emoji, pasted mojibake) must reach the validation rules as U+FFFD, the way
//! the old JS implementation's plain string handling saw it — not fail the
//! whole call as a malformed request.

#[allow(unused_imports)]
use crate::js::{js_trim, utf16_len};
#[allow(unused_imports)]
use regex::Regex;
#[allow(unused_imports)]
use serde_json::{json, Map, Value};
#[allow(unused_imports)]
use std::collections::{HashMap, HashSet};
#[allow(unused_imports)]
use std::sync::{Mutex, OnceLock};
#[allow(unused_imports)]
use url::Url;

mod candidate;
mod facts;
mod js_semantics;
mod routing_block;
mod routing_target;
mod selection;
#[cfg(test)]
mod tests;

pub use self::facts::{custom_endpoint_error, facts, protocol_of, trust_domain_of};
pub use self::js_semantics::{DEFAULT_SMART_AUX_TIMEOUT_MS, DEFAULT_SMART_REEVAL_INTERVAL_MS};
pub use self::routing_target::{jev_target, validate_routing_target};
pub(crate) use self::selection::normalize_stored_selection;
pub use self::selection::{
    catalog_app_types, normalize_stored_provider_selection,
    normalize_stored_provider_selection_detail, primary_provider_candidate, provider_selection_dto,
    selection_clis, validate_provider_selection,
};

#[allow(unused_imports)]
use self::candidate::{
    candidate_failure, candidate_problem, candidate_value, catalog_from_answer, flags_from,
    native_vendor_of, validate_candidate, CandidateContext, CandidateOutcome, Catalog, Flags,
    Pending, Run,
};
#[allow(unused_imports)]
use self::facts::{
    custom_endpoint_error_value, facts_flag, facts_text, fail, fail_with_code, ok_null,
    protocol_of_value, require_facts, stringify_option, trust_domain_of_value, Facts, Gateway,
};
#[allow(unused_imports)]
use self::js_semantics::{
    array_length, compile_regex, format_number, get, includes_value, is_js_object, is_nullish,
    is_safe_integer, js_member_string, js_number, js_string, js_string_or_empty, json_equal,
    local_regex, parse_number_text, regex_cache, same_value_zero, tag, truthy, truthy_opt,
    value_is, value_is_empty_string, AUTO_CLIS, AUTO_PROVIDER_ID_PATTERN, CLI_SWITCH_POLICIES,
    CUSTOM_ROUTING_API_KEY_PREFIX, DEFAULT_ROUTING_TIMEOUT_MS,
    LEGACY_CUSTOM_ROUTING_API_KEY_PREFIX, LOOPBACK_HOSTS, MAX_ATTEMPTS, MAX_CANDIDATES,
    MAX_CANDIDATE_PRIORITY, MAX_PRESET_ID, MAX_REGEX_CACHE_ENTRIES, MAX_ROUTING_TIMEOUT_MS,
    MAX_SMART_AUX_TIMEOUT_MS, MAX_SMART_REEVAL_INTERVAL_MS, MAX_TIERS, MIN_ROUTING_TIMEOUT_MS,
    MIN_SMART_AUX_TIMEOUT_MS, MODEL_ID_PATTERN, MULTI_PROTOCOL_CLIS, PROTOCOLS,
    PROVIDER_ID_PATTERN, ROUTING_ESCALATION_KEYS, ROUTING_EVALUATORS, ROUTING_MODEL_ID_PATTERN,
    ROUTING_ON_UNKNOWN, ROUTING_POOL_MODES, ROUTING_PREFERENCES, ROUTING_PROVIDERS,
    ROUTING_TIERINGS, TAG_BIGINT, TAG_NUMBER, TIER_KEY_PATTERN, VAULT_NAME_PATTERN,
};
#[allow(unused_imports)]
use self::routing_block::{tier_order_for, validate_routing, RoutingOutcome};
#[allow(unused_imports)]
use self::routing_target::{jev_target_value, routing_source, validate_routing_target_value};
#[allow(unused_imports)]
use self::selection::{
    lane_label, normalize_request, normalize_result, ok_selection, preset_provenance,
    priority_less_than, run_selection, selected_protocol,
};
