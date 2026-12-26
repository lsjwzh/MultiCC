//! Auto Provider turn runtime — the Rust half of
//! `src/chat/auto-provider-runtime.js`.
//!
//! The runtime owns per-session route state and turns a pool snapshot into
//! routing decisions. Assembling that snapshot (provider catalog, limit cache,
//! quota guard, price table) is host I/O and stays in JavaScript; this module
//! takes the snapshot as plain data and answers the questions that must not be
//! duplicated.
//!
//! [`retry_not_before`] is the read-only fact the unattended supervisor parks
//! on: the earliest epoch-ms at which this session's own lane could accept a
//! turn again. It never mutates anything, so it is safe to ask at any time.
//!
//! Behaviour is frozen by
//! `native/core/tests/fixtures/auto-provider-runtime.json`, recorded from the
//! Node oracle before the migration (see
//! `scripts/generate-auto-provider-fixtures.js`).

#[allow(unused_imports)]
use crate::auto_provider_policy::{choose_candidate, failover_safety};
#[allow(unused_imports)]
use crate::js::serde::{js_string, js_to_number, truthy, truthy_opt};
#[allow(unused_imports)]
use crate::route_health::{FaultReport, RouteHealthLedger};
#[allow(unused_imports)]
use crate::smart_routing::{
    self, AuxGate, ExternalVerdict, SmartCandidateInput, SmartPreference, SmartSelectRequest,
    TaskEvalInput, TaskTier,
};
#[allow(unused_imports)]
use serde_json::{json, Map, Value};
#[allow(unused_imports)]
use std::collections::BTreeMap;

mod chooser;
mod smart_bridge;
#[cfg(test)]
mod tests;
mod turn_machine;
mod value_ext;

pub use self::chooser::retry_not_before;
pub use self::turn_machine::Runtime;

#[allow(unused_imports)]
use self::chooser::{
    choose, emit_effect, envelope, envelope_error, envelope_undefined, info_effect, is_text,
    lane_family, later, member, number_or_nan, project_candidate, safety, Choose,
};
#[allow(unused_imports)]
use self::smart_bridge::{
    choose_smart, extract_fault_report, extract_model_options, parse_tier_text, SmartSessionLock,
};
#[allow(unused_imports)]
use self::turn_machine::{lane_counts, Turn};
#[allow(unused_imports)]
use self::value_ext::{
    cli_switch, contains_value, field, field_text, is_exhausted, is_smart_routing, lane_of,
    list_of, map, max_attempts, object, or_null, prefers_max_quota, provider_id_of, put, record,
    routing_configured, smart_allow_auto_effort, smart_preference_of, smart_reeval_interval_ms,
    sticky_enabled, strict_eq, text, CANDIDATE_FIELDS, MAX_TURNS, UNSAFE_HANDOFF_REASONS,
};
