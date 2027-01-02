//! 借道出去（lender 侧）Token 用量独立日账本与汇总。
//!
//! 账本路径：`<data_root>/provider-relay-usage.json`。
//! 结构：`{ "<YYYY-MM-DD>": { "<shareId>": { shareId, appType, providerId, providerName, label, mode, tokenFingerprint, byModel: { "<model>": RelayUsageDelta } } } }`。
//! 快照保存 `label` 与 `providerName`，确保分享撤销或 Provider 删除后历史仍可读。

use chrono::{Datelike, Local, NaiveDate, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

pub const LEDGER_FILE: &str = "provider-relay-usage.json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayShareMeta {
    pub share_id: String,
    pub app_type: String,
    pub provider_id: String,
    pub provider_name: String,
    pub label: String,
    pub mode: String,
    pub token_fingerprint: String,
}

impl RelayShareMeta {
    pub fn from_authorize_verdict(verdict: &Value) -> Option<Self> {
        let share = verdict.get("share").filter(|v| v.is_object());
        let text = |key: &str| {
            share
                .and_then(|s| s.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("")
                .to_owned()
        };
        let share_id = {
            let id = text("id");
            if !id.is_empty() {
                id
            } else {
                verdict
                    .get("shareId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("")
                    .to_owned()
            }
        };
        if share_id.is_empty() {
            return None;
        }
        Some(Self {
            share_id,
            app_type: text("appType"),
            provider_id: text("providerId"),
            provider_name: text("providerName"),
            label: text("label"),
            mode: text("mode"),
            token_fingerprint: text("tokenFingerprint"),
        })
    }
}

#[derive(Clone, Debug)]
pub struct RelayUsageContext {
    pub data_root: PathBuf,
    pub share: RelayShareMeta,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RelayUsageDelta {
    /// 新鲜输入（不含 cacheWrite / cacheRead）。
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub requests: u64,
    pub turns: u64,
    pub requests_without_usage: u64,
}

impl RelayUsageDelta {
    pub fn fresh_total(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    pub fn inclusive_total(&self) -> u64 {
        self.fresh_total()
            .saturating_add(self.cache_write)
            .saturating_add(self.cache_read)
    }

    pub fn has_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_write > 0
            || self.cache_read > 0
    }

    pub fn add_assign(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cache_write = self.cache_write.saturating_add(other.cache_write);
        self.cache_read = self.cache_read.saturating_add(other.cache_read);
        self.requests = self.requests.saturating_add(other.requests);
        self.turns = self.turns.saturating_add(other.turns);
        self.requests_without_usage = self
            .requests_without_usage
            .saturating_add(other.requests_without_usage);
    }

    fn from_value(value: &Value) -> Self {
        let read = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
        Self {
            input_tokens: read("inputTokens"),
            output_tokens: read("outputTokens"),
            cache_write: read("cacheWrite"),
            cache_read: read("cacheRead"),
            requests: read("requests"),
            turns: read("turns"),
            requests_without_usage: read("requestsWithoutUsage"),
        }
    }

    fn to_json(self) -> Value {
        json!({
            "inputTokens": self.input_tokens,
            "outputTokens": self.output_tokens,
            "cacheWrite": self.cache_write,
            "cacheRead": self.cache_read,
            "requests": self.requests,
            "turns": self.turns,
            "requestsWithoutUsage": self.requests_without_usage,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShareTokenTotals {
    pub total_tokens: u64,
    pub fresh_tokens: u64,
    pub today_tokens: u64,
    pub today_fresh_tokens: u64,
}

fn process_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn local_day_today() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

pub fn read_ledger(root: &Path) -> Result<Value, String> {
    let path = root.join(LEDGER_FILE);
    match std::fs::read(path) {
        Ok(bytes) => {
            let ledger: Value =
                serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
            if !ledger.is_object() {
                return Err("invalid relay usage ledger".into());
            }
            Ok(ledger)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(error.to_string()),
    }
}

pub fn record(
    root: &Path,
    day: &str,
    meta: &RelayShareMeta,
    model: &str,
    delta: RelayUsageDelta,
) -> Result<(), String> {
    record_many(root, day, meta, &[(model, delta)])
}

pub fn record_many(
    root: &Path,
    day: &str,
    meta: &RelayShareMeta,
    entries: &[(&str, RelayUsageDelta)],
) -> Result<(), String> {
    let share_id = meta.share_id.trim();
    if share_id.is_empty() || entries.is_empty() {
        return Ok(());
    }
    let _in_proc = process_lock().lock().unwrap_or_else(|e| e.into_inner());
    let file = root.join(LEDGER_FILE);
    let _file_lock = crate::provider_store::lock(&file)?;
    let mut ledger = read_ledger(root)?;
    let days = ledger.as_object_mut().ok_or("invalid relay usage ledger")?;
    let day_entry = days.entry(day.to_owned()).or_insert_with(|| json!({}));
    if !day_entry.is_object() {
        return Err("invalid relay usage day group".into());
    }
    let share_entry = day_entry
        .as_object_mut()
        .expect("day object")
        .entry(share_id.to_owned())
        .or_insert_with(|| {
            json!({
                "shareId": share_id,
                "appType": "",
                "providerId": "",
                "providerName": "",
                "label": "",
                "mode": "",
                "tokenFingerprint": "",
                "byModel": {},
            })
        });
    let share_obj = share_entry
        .as_object_mut()
        .ok_or("invalid relay usage share bucket")?;
    share_obj.insert("shareId".into(), json!(share_id));
    for (key, value) in [
        ("appType", meta.app_type.as_str()),
        ("providerId", meta.provider_id.as_str()),
        ("providerName", meta.provider_name.as_str()),
        ("label", meta.label.as_str()),
        ("mode", meta.mode.as_str()),
        ("tokenFingerprint", meta.token_fingerprint.as_str()),
    ] {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            share_obj.insert(key.into(), json!(trimmed));
        } else if !share_obj.contains_key(key) {
            share_obj.insert(key.into(), json!(""));
        }
    }
    let by_model = share_obj
        .entry("byModel".to_owned())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("invalid relay usage byModel group")?;
    for (raw_model, delta) in entries {
        let model = {
            let trimmed = raw_model.trim();
            if trimmed.is_empty() {
                "unknown"
            } else {
                trimmed
            }
        };
        let mut current = by_model
            .get(model)
            .map(RelayUsageDelta::from_value)
            .unwrap_or_default();
        current.add_assign(delta);
        by_model.insert(model.to_owned(), current.to_json());
    }
    crate::state_file::write_json_atomic(&file, &ledger).map_err(|error| error.to_string())
}

#[derive(Default)]
struct ShareAgg {
    share_id: String,
    label: String,
    provider_id: String,
    provider_name: String,
    app_type: String,
    mode: String,
    token_fingerprint: String,
    totals: RelayUsageDelta,
    by_model: BTreeMap<String, RelayUsageDelta>,
}

impl ShareAgg {
    fn update_meta(&mut self, share_id: &str, obj: &Map<String, Value>) {
        if self.share_id.is_empty() {
            self.share_id = share_id.to_owned();
        }
        let assign_if_nonempty = |slot: &mut String, key: &str| {
            if let Some(val) = obj
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                *slot = val.to_owned();
            }
        };
        assign_if_nonempty(&mut self.label, "label");
        assign_if_nonempty(&mut self.provider_id, "providerId");
        assign_if_nonempty(&mut self.provider_name, "providerName");
        assign_if_nonempty(&mut self.app_type, "appType");
        assign_if_nonempty(&mut self.mode, "mode");
        assign_if_nonempty(&mut self.token_fingerprint, "tokenFingerprint");
    }

    fn to_json(&self) -> Value {
        let mut by_model = Map::new();
        for (model, delta) in &self.by_model {
            by_model.insert(model.clone(), delta.to_json());
        }
        json!({
            "shareId": self.share_id,
            "label": self.label,
            "providerId": self.provider_id,
            "providerName": self.provider_name,
            "appType": self.app_type,
            "mode": self.mode,
            "tokenFingerprint": self.token_fingerprint,
            "inputTokens": self.totals.input_tokens,
            "outputTokens": self.totals.output_tokens,
            "cacheWrite": self.totals.cache_write,
            "cacheRead": self.totals.cache_read,
            "requests": self.totals.requests,
            "turns": self.totals.turns,
            "requestsWithoutUsage": self.totals.requests_without_usage,
            "byModel": by_model,
        })
    }
}

#[derive(Default)]
struct WindowAgg {
    totals: RelayUsageDelta,
    by_share: HashMap<String, ShareAgg>,
    by_model: BTreeMap<String, RelayUsageDelta>,
}

impl WindowAgg {
    fn to_json(&self) -> Value {
        let mut shares: Vec<&ShareAgg> = self.by_share.values().collect();
        shares.sort_by(|a, b| {
            b.totals
                .inclusive_total()
                .cmp(&a.totals.inclusive_total())
                .then_with(|| a.share_id.cmp(&b.share_id))
        });
        let by_share: Vec<Value> = shares.into_iter().map(ShareAgg::to_json).collect();
        let mut by_model = Map::new();
        for (model, delta) in &self.by_model {
            by_model.insert(model.clone(), delta.to_json());
        }
        json!({
            "totals": self.totals.to_json(),
            "byShare": by_share,
            "byModel": by_model,
        })
    }
}

fn parse_day_key(day: &str) -> Option<NaiveDate> {
    let date = NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    (date.format("%Y-%m-%d").to_string() == day).then_some(date)
}

pub fn summarize(ledger: &Value, today: NaiveDate) -> Value {
    let week_start = today - chrono::Duration::days(today.weekday().num_days_from_monday().into());
    let month_start = today.with_day(1).unwrap_or(today);

    let mut w_today = WindowAgg::default();
    let mut w_week = WindowAgg::default();
    let mut w_month = WindowAgg::default();
    let mut w_all = WindowAgg::default();
    let mut by_day: BTreeMap<String, u64> = BTreeMap::new();
    let mut by_day_fresh: BTreeMap<String, u64> = BTreeMap::new();

    let mut day_keys: Vec<(&String, &Value, NaiveDate)> = ledger
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(day, val)| parse_day_key(day).map(|date| (day, val, date)))
        .collect();
    day_keys.sort_by_key(|(_, _, date)| *date);

    for (day, shares_val, date) in day_keys {
        let Some(shares) = shares_val.as_object() else {
            continue;
        };
        let mut day_inclusive: u64 = 0;
        let mut day_fresh: u64 = 0;
        let in_today = date == today;
        let in_week = date >= week_start;
        let in_month = date >= month_start;

        for (share_id, share_val) in shares {
            let Some(share_obj) = share_val.as_object() else {
                continue;
            };
            let Some(models) = share_obj.get("byModel").and_then(Value::as_object) else {
                continue;
            };
            for (model, delta_val) in models {
                let delta = RelayUsageDelta::from_value(delta_val);
                day_inclusive = day_inclusive.saturating_add(delta.inclusive_total());
                day_fresh = day_fresh.saturating_add(delta.fresh_total());

                for (active, win) in [
                    (true, &mut w_all),
                    (in_month, &mut w_month),
                    (in_week, &mut w_week),
                    (in_today, &mut w_today),
                ] {
                    if !active {
                        continue;
                    }
                    win.totals.add_assign(&delta);
                    win.by_model
                        .entry(model.clone())
                        .or_default()
                        .add_assign(&delta);
                    let agg = win.by_share.entry(share_id.clone()).or_default();
                    agg.update_meta(share_id, share_obj);
                    agg.totals.add_assign(&delta);
                    agg.by_model
                        .entry(model.clone())
                        .or_default()
                        .add_assign(&delta);
                }
            }
        }

        if day_inclusive > 0 {
            *by_day.entry(day.clone()).or_insert(0) = by_day
                .get(day)
                .copied()
                .unwrap_or(0)
                .saturating_add(day_inclusive);
        }
        if day_fresh > 0 {
            *by_day_fresh.entry(day.clone()).or_insert(0) = by_day_fresh
                .get(day)
                .copied()
                .unwrap_or(0)
                .saturating_add(day_fresh);
        }
    }

    json!({
        "generatedAt": Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        "windows": {
            "today": w_today.to_json(),
            "week": w_week.to_json(),
            "month": w_month.to_json(),
            "all": w_all.to_json(),
        },
        "byDay": by_day,
        "byDayFresh": by_day_fresh,
    })
}

pub fn share_totals(ledger: &Value, today: NaiveDate) -> HashMap<String, ShareTokenTotals> {
    let mut totals: HashMap<String, ShareTokenTotals> = HashMap::new();
    for (day, shares_val) in ledger.as_object().into_iter().flatten() {
        let Some(date) = parse_day_key(day) else {
            continue;
        };
        let is_today = date == today;
        for (share_id, share_val) in shares_val.as_object().into_iter().flatten() {
            let Some(models) = share_val.get("byModel").and_then(Value::as_object) else {
                continue;
            };
            let entry = totals.entry(share_id.clone()).or_default();
            for delta_val in models.values() {
                let delta = RelayUsageDelta::from_value(delta_val);
                let inc = delta.inclusive_total();
                let fresh = delta.fresh_total();
                entry.total_tokens = entry.total_tokens.saturating_add(inc);
                entry.fresh_tokens = entry.fresh_tokens.saturating_add(fresh);
                if is_today {
                    entry.today_tokens = entry.today_tokens.saturating_add(inc);
                    entry.today_fresh_tokens = entry.today_fresh_tokens.saturating_add(fresh);
                }
            }
        }
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "multicc-relay-usage-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn meta(share_id: &str, label: &str, provider_name: &str) -> RelayShareMeta {
        RelayShareMeta {
            share_id: share_id.into(),
            app_type: "claude".into(),
            provider_id: "p1".into(),
            provider_name: provider_name.into(),
            label: label.into(),
            mode: "proxy".into(),
            token_fingerprint: "abcdef012345".into(),
        }
    }

    #[test]
    fn record_round_trip_preserves_snapshot_and_defaults_empty_model() {
        let dir = temp_dir();
        let m1 = meta("s1", "Alice Laptop", "Main Claude");
        record(
            &dir,
            "2027-01-02",
            &m1,
            "  ",
            RelayUsageDelta {
                input_tokens: 100,
                output_tokens: 20,
                cache_write: 5,
                cache_read: 50,
                requests: 1,
                turns: 0,
                requests_without_usage: 0,
            },
        )
        .unwrap();

        // Update with empty label/providerName must NOT wipe existing snapshot values.
        let m2 = meta("s1", "", "");
        record_many(
            &dir,
            "2027-01-02",
            &m2,
            &[
                (
                    "unknown",
                    RelayUsageDelta {
                        input_tokens: 10,
                        output_tokens: 5,
                        requests: 1,
                        ..Default::default()
                    },
                ),
                (
                    "claude-sonnet-4",
                    RelayUsageDelta {
                        input_tokens: 40,
                        output_tokens: 10,
                        turns: 1,
                        ..Default::default()
                    },
                ),
            ],
        )
        .unwrap();

        let ledger = read_ledger(&dir).unwrap();
        let entry = &ledger["2027-01-02"]["s1"];
        assert_eq!(entry["label"], "Alice Laptop");
        assert_eq!(entry["providerName"], "Main Claude");
        assert_eq!(entry["byModel"]["unknown"]["inputTokens"], 110);
        assert_eq!(entry["byModel"]["unknown"]["outputTokens"], 25);
        assert_eq!(entry["byModel"]["unknown"]["requests"], 2);
        assert_eq!(entry["byModel"]["claude-sonnet-4"]["turns"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn summarize_handles_cross_month_week_boundary_and_sorting() {
        let dir = temp_dir();
        let s1 = meta("s1", "Alice", "Claude");
        let s2 = meta("s2", "Bob", "Codex");
        // today = 2027-01-02 (Saturday), Monday = 2026-12-28, month start = 2027-01-01
        record(
            &dir,
            "2026-11-01",
            &s1,
            "m-old",
            RelayUsageDelta {
                input_tokens: 1000,
                output_tokens: 100,
                requests: 1,
                ..Default::default()
            },
        )
        .unwrap();
        record(
            &dir,
            "2026-12-28",
            &s1,
            "m-week",
            RelayUsageDelta {
                input_tokens: 200,
                output_tokens: 50,
                requests: 1,
                ..Default::default()
            },
        )
        .unwrap();
        record(
            &dir,
            "2027-01-01",
            &s2,
            "m-month",
            RelayUsageDelta {
                input_tokens: 300,
                output_tokens: 30,
                cache_read: 70,
                requests: 1,
                ..Default::default()
            },
        )
        .unwrap();
        record(
            &dir,
            "2027-01-02",
            &s2,
            "m-today",
            RelayUsageDelta {
                input_tokens: 10,
                output_tokens: 5,
                requests: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let ledger = read_ledger(&dir).unwrap();
        let today = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        let summary = summarize(&ledger, today);

        assert_eq!(summary["windows"]["today"]["totals"]["inputTokens"], 10);
        assert_eq!(summary["windows"]["month"]["totals"]["inputTokens"], 310);
        assert_eq!(summary["windows"]["week"]["totals"]["inputTokens"], 510);
        assert_eq!(summary["windows"]["all"]["totals"]["inputTokens"], 1510);
        // 2026-12-28 is in week (Monday) but NOT month (Jan 1).
        assert!(summary["windows"]["month"]["byShare"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["shareId"] != "s1"));
        assert_eq!(summary["windows"]["all"]["byShare"][0]["shareId"], "s1");
        assert_eq!(summary["byDay"]["2027-01-01"], 400);
        assert_eq!(summary["byDayFresh"]["2027-01-01"], 330);

        let totals = share_totals(&ledger, today);
        assert_eq!(totals["s1"].total_tokens, 1350);
        assert_eq!(totals["s1"].today_tokens, 0);
        assert_eq!(totals["s2"].total_tokens, 415);
        assert_eq!(totals["s2"].fresh_tokens, 345);
        assert_eq!(totals["s2"].today_tokens, 15);
        assert_eq!(totals["s2"].today_fresh_tokens, 15);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
