//! Auto Provider selection identity — the Rust half of
//! `src/chat/auto-provider-selection-key.js`.
//!
//! A session remembers the route it settled on. Session records are cloned
//! during a CLI handoff and persistence hydration, so the key must not depend on
//! object identity: only a real policy change may reset the sticky route. The
//! key is therefore the normalized selection, serialized in a fixed property
//! order, with the preset provenance removed.
//!
//! `presetId` is a display label ("this pool came from preset X"), not routing
//! policy: saving the same pool again under another preset must not reset the
//! session's sticky route or its notes.
//!
//! Normalization itself belongs to the retained
//! [`crate::auto_provider_config`] bridge; this module only derives the key.
//! The fixture `native/core/tests/fixtures/auto-provider-selection-key.json`
//! records, per case, both the normalized selection and its key, so the
//! derivation is replayed without the cross-module facts the JS bridge
//! assembles at load.

use serde_json::Value;

use crate::auto_provider_config::normalize_stored_selection;
use crate::js::serde::truthy;

/// `selectionKey(selection)`.
///
/// `request` is the same `{ facts, input }` envelope the config bridge uses.
/// The answer is JSON text — a quoted key, or the four characters `null` when
/// the selection is invalid, matching the old `return null` path and the
/// conventions of the other native calls.
pub fn selection_key(request: &str) -> Result<String, String> {
    // Normalization answers `Some(null)` for an unusable selection; the old
    // `if (!normalized) return null` also covers any other falsy value.
    match normalize_stored_selection(request)? {
        Some(selection) if truthy(&selection) => {
            serde_json::to_string(&key_of(&selection)).map_err(|error| error.to_string())
        }
        _ => Ok("null".to_string()),
    }
}

/// The key of an already-normalized selection: the policy object without its
/// preset provenance, serialized compactly.
///
/// The normalized value preserves property order (`serde_json` runs with
/// `preserve_order`), so removing a key that normalization always appends last
/// leaves every other position untouched.
pub fn key_of(selection: &Value) -> String {
    let mut policy = selection.clone();
    if let Value::Object(map) = &mut policy {
        // `shift_remove`, not `remove`: the latter swaps the last entry into the
        // hole under `preserve_order`, which would reorder the key whenever
        // presetId is not last.
        map.shift_remove("presetId");
    }
    policy.to_string()
}

/// Canonical routing policy for equivalence checks: drops non-policy metadata
/// (`presetId`) and legacy no-op fields (`allowCrossTrust`, retained on the v1
/// wire schema for backward compatibility while cross-trust pools are always
/// allowed).
pub fn canonical_policy(selection: &Value) -> Value {
    let mut policy = selection.clone();
    if let Value::Object(map) = &mut policy {
        map.shift_remove("presetId");
        map.shift_remove("allowCrossTrust");
    }
    policy
}

/// Whether two normalized `providerSelection` values describe the same routing
/// policy, ignoring display provenance (`presetId`) and the legacy no-op
/// `allowCrossTrust` flag.
pub fn same_policy(left: &Value, right: &Value) -> bool {
    canonical_policy(left) == canonical_policy(right)
}

/// Whether a stored `autoProviderLastRoute.selectionKey` string matches the
/// current normalized `selection`. Remains compatible with already-stored keys
/// whose `allowCrossTrust` value differs (or is absent).
pub fn keys_match(stored: Option<&str>, selection: &Value) -> bool {
    let Some(stored) = stored.filter(|s| !s.is_empty()) else {
        return false;
    };
    if stored == key_of(selection) {
        return true;
    }
    serde_json::from_str::<Value>(stored).is_ok_and(|parsed| same_policy(&parsed, selection))
}

/// Whether two serialized `selectionKey` JSON values describe the same routing
/// policy. Falls back to exact equality for non-string or non-JSON values.
pub fn key_values_match(left: Option<&Value>, right: Option<&Value>) -> bool {
    if left == right {
        return true;
    }
    if let (Some(Value::String(a)), Some(Value::String(b))) = (left, right) {
        if let (Ok(pa), Ok(pb)) = (
            serde_json::from_str::<Value>(a),
            serde_json::from_str::<Value>(b),
        ) {
            return same_policy(&pa, &pb);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn fixture() -> Value {
        serde_json::from_str(include_str!(
            "../tests/fixtures/auto-provider-selection-key.json"
        ))
        .expect("selection-key fixture")
    }

    /// Keys derived from the recorded normalized selections, by label.
    fn derived_keys(case: &Value) -> HashMap<String, Option<String>> {
        let mut keys = HashMap::new();
        for call in case["calls"].as_array().unwrap() {
            let label = call["label"].as_str().unwrap().to_string();
            let key = match &call["normalized"] {
                Value::Null => None,
                normalized => Some(key_of(normalized)),
            };
            keys.insert(label, key);
        }
        keys
    }

    #[test]
    fn key_derivation_replays_the_frozen_fixture() {
        for case in fixture()["cases"].as_array().unwrap() {
            let keys = derived_keys(case);
            let expect = &case["expect"]["keys"];
            for (label, expected) in expect.as_object().unwrap() {
                let got = match keys.get(label).unwrap_or_else(|| panic!("{label} missing")) {
                    Some(key) => json!(key),
                    None => Value::Null,
                };
                assert_eq!(&got, expected, "{} ({label})", case["name"]);
            }
            for (pair, expected) in case["expect"]["equal"].as_object().unwrap() {
                let (left, right) = pair.split_once('=').unwrap();
                let same = keys[left] == keys[right];
                assert_eq!(json!(same), *expected, "{} ({pair})", case["name"]);
            }
        }
    }

    #[test]
    fn preset_provenance_is_not_part_of_the_key() {
        let base = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [],
            "presetId": "preset-a",
        });
        let other = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [],
            "presetId": "preset-b",
        });
        assert_eq!(key_of(&base), key_of(&other));
        assert_eq!(
            key_of(&base),
            json!({ "version": 1, "mode": "auto", "candidates": [] }).to_string()
        );
    }

    #[test]
    fn property_order_survives_key_removal() {
        // A selection whose presetId is not last keeps the surrounding order:
        // `delete` only drops the one key.
        let selection = json!({
            "presetId": "p",
            "version": 1,
            "mode": "auto",
            "protocol": "anthropic",
        });
        assert_eq!(
            key_of(&selection),
            r#"{"version":1,"mode":"auto","protocol":"anthropic"}"#
        );
    }

    #[test]
    fn key_is_stable_across_json_round_trips() {
        let selection = json!({ "version": 1, "mode": "auto", "candidates": [], "sticky": true });
        let clone: Value = serde_json::from_str(&selection.to_string()).unwrap();
        assert_eq!(key_of(&selection), key_of(&clone));
    }

    #[test]
    fn allow_cross_trust_does_not_break_policy_equivalence_or_legacy_keys() {
        let legacy_false = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [{"providerId": "a", "enabled": true}],
            "sticky": true,
            "preferMaxQuota": true,
            "allowCrossTrust": false,
            "presetId": "preset-1",
        });
        let normalized_true = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [{"providerId": "a", "enabled": true}],
            "sticky": true,
            "preferMaxQuota": true,
            "allowCrossTrust": true,
            "presetId": "preset-2",
        });
        let omitted_flag = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [{"providerId": "a", "enabled": true}],
            "sticky": true,
            "preferMaxQuota": true,
        });
        let changed_policy = json!({
            "version": 1,
            "mode": "auto",
            "candidates": [{"providerId": "a", "enabled": true}],
            "sticky": false,
            "preferMaxQuota": true,
            "allowCrossTrust": true,
        });

        assert!(same_policy(&legacy_false, &normalized_true));
        assert!(same_policy(&legacy_false, &omitted_flag));
        assert!(!same_policy(&normalized_true, &changed_policy));

        let legacy_key = key_of(&legacy_false);
        assert!(keys_match(Some(&legacy_key), &normalized_true));
        assert!(keys_match(Some(&legacy_key), &omitted_flag));
        assert!(!keys_match(Some(&legacy_key), &changed_policy));

        let true_key = json!(key_of(&normalized_true));
        let false_key = json!(legacy_key);
        let changed_key = json!(key_of(&changed_policy));
        assert!(key_values_match(Some(&false_key), Some(&true_key)));
        assert!(!key_values_match(Some(&false_key), Some(&changed_key)));
        assert!(!key_values_match(None, Some(&true_key)));
    }
}
