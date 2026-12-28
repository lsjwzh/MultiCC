//! Usage DTOs shared with the compatibility host's on-disk ledgers.
use chrono::{Datelike, Local, NaiveDate};
use multicc_core::{
    js::{self, JsValue as V},
    provider_store, quota_guard, state_file,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

const MAX_COUNT: u64 = 9_007_199_254_740_991;

fn count(value: &Value) -> u64 {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|value| *value <= MAX_COUNT)
        .unwrap_or(0)
}

fn sum(a: u64, b: u64) -> u64 {
    a.saturating_add(b).min(MAX_COUNT)
}

#[derive(Clone, Copy, Default)]
struct CodexUsage {
    fresh: u64,
    cached: u64,
    write: u64,
    output: u64,
    reasoning: u64,
}

impl CodexUsage {
    fn read(usage: &Value) -> Self {
        let cache_read = usage
            .get("cache_read_input_tokens")
            .filter(|value| !value.is_null());
        let cached = count(cache_read.unwrap_or(&usage["cached_input_tokens"]));
        let input = count(&usage["input_tokens"]);
        Self {
            fresh: if cache_read.is_some() {
                input
            } else {
                input.saturating_sub(cached)
            },
            cached,
            write: count(&usage["cache_creation_input_tokens"]),
            output: count(&usage["output_tokens"]),
            reasoning: count(&usage["reasoning_output_tokens"]),
        }
    }

    // Kept for the usage rollup wiring that lands with the next native-chat batch.
    #[allow(dead_code)]
    fn is_zero(self) -> bool {
        self.fresh == 0
            && self.cached == 0
            && self.write == 0
            && self.output == 0
            && self.reasoning == 0
    }

    #[allow(dead_code)]
    fn add(self, other: Self) -> Self {
        Self {
            fresh: sum(self.fresh, other.fresh),
            cached: sum(self.cached, other.cached),
            write: sum(self.write, other.write),
            output: sum(self.output, other.output),
            reasoning: sum(self.reasoning, other.reasoning),
        }
    }

    fn delta(self, previous: Self) -> Option<Self> {
        Some(Self {
            fresh: self.fresh.checked_sub(previous.fresh)?,
            cached: self.cached.checked_sub(previous.cached)?,
            write: self.write.checked_sub(previous.write)?,
            output: self.output.checked_sub(previous.output)?,
            reasoning: self.reasoning.saturating_sub(previous.reasoning),
        })
    }

    fn to_usage(self, usage: &Value) -> Value {
        let mut usage = usage.as_object().cloned().unwrap_or_default();
        for (key, count) in [
            ("input_tokens", self.fresh),
            ("cached_input_tokens", self.cached),
            ("cache_read_input_tokens", self.cached),
            ("cache_creation_input_tokens", self.write),
            ("output_tokens", self.output),
            ("reasoning_output_tokens", self.reasoning),
            (
                "total_tokens",
                sum(sum(self.fresh, self.cached), self.output),
            ),
        ] {
            usage.insert(key.into(), json!(count));
        }
        Value::Object(usage)
    }
}

fn codex_snapshot(row: &V, key: &str) -> Option<Value> {
    let usage = js::to_serde(row.get(key)?);
    let object = usage.as_object()?;
    (key == "usageCumulative"
        || object.contains_key("cached_input_tokens")
        || object.contains_key("reasoning_output_tokens"))
    .then_some(usage)
}

#[derive(Default)]
pub struct History {
    baselines: HashMap<String, CodexUsage>,
    counts: Counts,
}

impl History {
    /// Observe every saved row in order before selecting the requested page.
    pub fn observe(&mut self, row: &V, per_turn: bool) -> Option<V> {
        if !super::is_role(row, "assistant") {
            return None;
        }
        let epoch = super::optional_text(row, "usageEpoch").unwrap_or_else(|| "legacy".into());
        let usage = row.get("usage").map(js::to_serde).unwrap_or_default();
        let mut projected = None;
        if js::truthy_opt(row.get("usageCumulative")) {
            if let Some(cumulative) = codex_snapshot(row, "usageCumulative") {
                self.baselines.insert(epoch, CodexUsage::read(&cumulative));
            }
        } else if !per_turn
            && (usage.get("cached_input_tokens").is_some()
                || usage.get("reasoning_output_tokens").is_some())
        {
            let current = CodexUsage::read(&usage);
            let delta = self
                .baselines
                .insert(epoch, current)
                .and_then(|previous| current.delta(previous))
                .unwrap_or(current);
            projected = Some(delta.to_usage(&usage));
        }
        if let Some(counts) = Counts::result(projected.as_ref().unwrap_or(&usage)) {
            self.counts.add(counts);
        }
        projected.map(super::value)
    }

    pub fn total(&self) -> V {
        super::value(
            Counts {
                known: self.counts.turns == 0 || self.counts.known,
                ..self.counts
            }
            .bucket(),
        )
    }
}

pub fn wire_row(row: &mut V, usage: Option<V>) {
    if let V::Object(fields) = row {
        fields.retain(|(key, _)| key != "usageCumulative" && key != "usageEpoch");
    }
    if let Some(usage) = usage {
        quota_guard::set(row, "usage", usage);
    }
}

#[derive(Clone, Copy, Default)]
struct Counts {
    input: u64,
    fresh: u64,
    read: u64,
    write: u64,
    output: u64,
    turns: u64,
    known: bool,
}

impl Counts {
    fn merge_usage(prev: Option<Self>, usage: &Value) -> Option<Self> {
        let obj = usage.as_object()?;
        let has_input = obj.get("input_tokens").is_some_and(|v| !v.is_null());
        let has_read = obj
            .get("cache_read_input_tokens")
            .is_some_and(|v| !v.is_null());
        let has_write = obj
            .get("cache_creation_input_tokens")
            .is_some_and(|v| !v.is_null());
        let has_output = obj.get("output_tokens").is_some_and(|v| !v.is_null());
        if !(has_input || has_read || has_write || has_output) {
            return prev;
        }
        let raw_fresh = count(&usage["input_tokens"]);
        let raw_read = count(&usage["cache_read_input_tokens"]);
        let raw_write = count(&usage["cache_creation_input_tokens"]);
        let raw_output = count(&usage["output_tokens"]);
        let Some(mut cur) = prev else {
            let input = sum(sum(raw_fresh, raw_read), raw_write);
            return (input != 0 || raw_output != 0).then_some(Self {
                input,
                fresh: raw_fresh,
                read: raw_read,
                write: raw_write,
                output: raw_output,
                turns: 1,
                known: true,
            });
        };
        let prev_cache = sum(cur.read, cur.write);
        let new_cache = sum(raw_read, raw_write);
        let new_prompt = sum(raw_fresh, new_cache);
        // Upstreams like Kimi send unsplit total prompt tokens in `input_tokens`
        // (with cache_read=0, output=0) at `message_start`, then emit the true
        // fresh/cache_read split and output_tokens in `message_delta`.
        if new_prompt > 0 && new_cache > prev_cache {
            if has_input {
                cur.fresh = raw_fresh;
            }
            if has_read {
                cur.read = raw_read;
            }
            if has_write {
                cur.write = raw_write;
            }
        } else {
            if has_input && raw_fresh > cur.fresh && (prev_cache == 0 || new_cache == prev_cache) {
                cur.fresh = raw_fresh;
            }
            if has_read {
                cur.read = cur.read.max(raw_read);
            }
            if has_write {
                cur.write = cur.write.max(raw_write);
            }
        }
        if has_output {
            cur.output = cur.output.max(raw_output);
        }
        cur.input = sum(sum(cur.fresh, cur.read), cur.write);
        Some(cur)
    }

    fn result(value: &Value) -> Option<Self> {
        let reported = count(&value["input_tokens"]);
        let read = count(&value["cache_read_input_tokens"]);
        let write = count(&value["cache_creation_input_tokens"]);
        let input = sum(sum(reported, read), write);
        // 未拆分的整段输入仍计入消耗，不能将其归为新增或缓存命中。
        let known = value["breakdownKnown"] != false;
        let output = count(&value["output_tokens"]);
        (input != 0 || output != 0).then_some(Self {
            input,
            fresh: if known { reported } else { 0 },
            read,
            write,
            output,
            turns: 1,
            known,
        })
    }

    fn from_bucket(value: &Value) -> Self {
        let input = value
            .get("consumedInputTokens")
            .filter(|value| !value.is_null())
            .unwrap_or(&value["inputTokens"]);
        Self {
            input: count(input),
            fresh: count(&value["freshInputTokens"]),
            read: count(&value["cacheReadTokens"]),
            write: count(&value["cacheWriteTokens"]),
            output: count(&value["outputTokens"]),
            turns: count(&value["turnCount"]),
            known: value["breakdownKnown"].as_bool().unwrap_or_else(|| {
                ["freshInputTokens", "cacheReadTokens", "cacheWriteTokens"]
                    .iter()
                    .any(|key| value.get(key).is_some())
            }),
        }
    }

    fn add(&mut self, other: Self) {
        self.input = sum(self.input, other.input);
        self.fresh = sum(self.fresh, other.fresh);
        self.read = sum(self.read, other.read);
        self.write = sum(self.write, other.write);
        self.output = sum(self.output, other.output);
        self.turns = sum(self.turns, other.turns);
        self.known |= other.known;
    }

    fn bucket(self) -> Value {
        json!({"inputTokens":self.input, "consumedInputTokens":self.input,"freshInputTokens":self.fresh,
            "cacheReadTokens":self.read,"cacheWriteTokens":self.write,"breakdownKnown":self.known,
            "outputTokens":self.output,"turnCount":self.turns})
    }

    fn window(self) -> Value {
        if self.turns == 0 && self.input == 0 && self.output == 0 {
            return Value::Null;
        }
        let mut bucket = self.bucket();
        bucket["unattributedInputTokens"] = json!(self
            .input
            .saturating_sub(sum(sum(self.fresh, self.read), self.write)));
        bucket
    }
}

fn read(file: &Path) -> Result<Value, String> {
    let data = provider_store::read(file)?.unwrap_or_else(|| json!({}));
    if !data.is_object() {
        return Err("invalid_usage_ledger".into());
    }
    Ok(data)
}

fn update(bucket: &mut Value, counts: Counts) {
    let mut total = Counts::from_bucket(bucket);
    total.add(counts);
    if !bucket.is_object() {
        *bucket = json!({});
    }
    for (key, value) in total.bucket().as_object().expect("usage bucket") {
        bucket[key] = value.clone();
    }
}

fn update_frame(file: &Path, update: impl FnOnce(&mut Value)) -> Result<Value, String> {
    let _lock = provider_store::lock(file)?;
    let mut data = read(file)?;
    update(&mut data);
    state_file::write_json_atomic(file, &data).map_err(|error| error.to_string())?;
    Ok(data)
}

pub fn record(
    root: &Path,
    session: &str,
    provider: &str,
    usage: &Value,
) -> Result<Option<Value>, String> {
    let Some(counts) = Counts::result(usage) else {
        return Ok(None);
    };
    let ledger = update_frame(&root.join("token_usage.json"), |data| {
        let bucket = &mut data[session];
        update(bucket, counts);
        if !bucket["byProvider"].is_object() {
            bucket["byProvider"] = json!({});
        }
        update(&mut bucket["byProvider"][provider], counts);
    })?;
    let day = Local::now().date_naive().to_string();
    if let Err(error) = update_frame(&root.join("token_daily.json"), |data| {
        if !data[&day].is_object() {
            data[&day] = json!({});
        }
        update(&mut data[&day][provider], counts);
    }) {
        eprintln!("[multicc-gateway] native Codex daily usage write failed: {error}");
    }
    Ok(Some(ledger[session].clone()))
}

pub fn windows(root: &Path, session: &str, provider: &str) -> Result<Value, String> {
    let day = Local::now().date_naive();
    let month = day.with_day(1).expect("first of the month");
    let week = day - chrono::Duration::days(i64::from(day.weekday().num_days_from_monday()));
    let daily = read(&root.join("token_daily.json"))?;
    let (mut today, mut this_week, mut this_month, mut all) = (
        Counts::default(),
        Counts::default(),
        Counts::default(),
        Counts::default(),
    );
    for (date, row) in daily.as_object().expect("usage ledger") {
        let Ok(date) = NaiveDate::parse_from_str(date, "%Y-%m-%d") else {
            continue;
        };
        let entry = Counts::from_bucket(&row[provider]);
        all.add(entry);
        if date < month {
            continue;
        }
        this_month.add(entry);
        if date < week {
            continue;
        }
        this_week.add(entry);
        if date == day {
            today.add(entry);
        }
    }
    let mut windows = json!({"today":today.window(),"week":this_week.window(),"month":this_month.window(),"all":all.window()});
    if windows["all"].is_null() {
        let ledger = read(&root.join("token_usage.json"))?;
        for row in ledger.as_object().expect("usage ledger").values() {
            all.add(Counts::from_bucket(&row["byProvider"][provider]));
        }
        windows["all"] = all.window();
        if windows["all"].is_null() {
            let session = Counts::from_bucket(&ledger[session]);
            windows["attributionUnknown"] = json!(session.input != 0 || session.output != 0);
        }
    }
    Ok(windows)
}

pub fn role(usage: &Value, provider: &str, name: &str, model: &Value) -> Option<Value> {
    let counts = Counts::result(usage)?;
    let mut main = role_bucket(counts);
    if !counts.known {
        main["inputTokens"] = json!(counts.input);
        main["breakdownKnown"] = json!(false);
        if usage["usageSource"] == "gemini-web2api" {
            main["usageSource"] = usage["usageSource"].clone();
        }
    }
    let mut row = main.clone();
    row["providerId"] = json!(provider);
    row["name"] = json!(name);
    row["model"] = model.clone();
    Some(json!({
        "main":main,"mainByProvider":[row],
        "sub":null,"subByProvider":[]
    }))
}

#[derive(Default)]
pub struct ObservedRoles {
    messages: BTreeMap<(bool, String), (String, Counts)>,
    main_order: Vec<String>,
    active_streams: HashMap<Option<String>, (bool, String, String)>,
}

impl ObservedRoles {
    fn record_message(&mut self, sub: bool, id: &str, model: &str, usage: &Value) {
        let key = (sub, id.to_owned());
        let prev = self.messages.get(&key).map(|(_, counts)| *counts);
        let Some(counts) = Counts::merge_usage(prev, usage) else {
            return;
        };
        if !sub && !self.messages.contains_key(&key) {
            self.main_order.push(id.to_owned());
        }
        let resolved_model = if model != "_default_" {
            model.to_owned()
        } else {
            self.messages
                .get(&key)
                .map(|(existing, _)| existing.clone())
                .unwrap_or_else(|| "_default_".to_owned())
        };
        self.messages.insert(key, (resolved_model, counts));
    }

    pub fn observe(&mut self, event: &Value) {
        let message = &event["message"];
        let Some(id) = message["id"].as_str().filter(|id| !id.is_empty()) else {
            return;
        };
        let model = message["model"]
            .as_str()
            .filter(|model| !model.is_empty())
            .unwrap_or("_default_");
        let sub = event["parent_tool_use_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty());
        self.record_message(sub, id, model, &message["usage"]);
    }

    pub fn observe_stream_event(&mut self, event: &Value) {
        let inner = &event["event"];
        let Some(kind) = inner["type"].as_str() else {
            return;
        };
        let parent = event["parent_tool_use_id"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        match kind {
            "message_start" => {
                let message = &inner["message"];
                let Some(id) = message["id"].as_str().filter(|id| !id.is_empty()) else {
                    return;
                };
                if message["model"].as_str() == Some("<synthetic>") {
                    return;
                }
                let model = message["model"]
                    .as_str()
                    .filter(|model| !model.is_empty())
                    .unwrap_or("_default_");
                let sub = parent.is_some();
                self.active_streams
                    .insert(parent, (sub, id.to_owned(), model.to_owned()));
                self.record_message(sub, id, model, &message["usage"]);
            }
            "message_delta" => {
                let Some((sub, id, model)) = self.active_streams.get(&parent).cloned() else {
                    return;
                };
                self.record_message(sub, &id, &model, &inner["usage"]);
            }
            "message_stop" => {
                self.active_streams.remove(&parent);
            }
            _ => {}
        }
    }

    pub fn request_metrics(
        &self,
        cli: &str,
        thread_id: &str,
        at_ms: i64,
        model_context_window: Option<u64>,
    ) -> Option<multicc_core::auto_context_rollover::LastContextUsage> {
        use multicc_core::auto_context_rollover::{LastContextUsage, RequestUsageSnapshot};
        let last_id = self.main_order.last()?;
        let (last_model, last_counts) = self.messages.get(&(false, last_id.clone()))?;
        let first_request = self.main_order.first().and_then(|first_id| {
            self.messages
                .get(&(false, first_id.clone()))
                .map(|(_, c)| RequestUsageSnapshot::from_counts(c.fresh, c.read, c.write, c.output))
        });
        let last_request = RequestUsageSnapshot::from_counts(
            last_counts.fresh,
            last_counts.read,
            last_counts.write,
            last_counts.output,
        );
        Some(LastContextUsage {
            cli: cli.to_owned(),
            thread_id: thread_id.to_owned(),
            at_ms,
            request_count: self.main_order.len() as u32,
            first_request,
            last_request,
            model_context_window,
            model: (last_model != "_default_").then(|| last_model.clone()),
        })
    }

    pub fn snapshot(
        &self,
        provider: &str,
        name: &str,
        model: &Value,
        result: &Value,
        has_agent_tool: bool,
    ) -> Option<Value> {
        if self.messages.is_empty() {
            return (!has_agent_tool)
                .then(|| role(result, provider, name, model))
                .flatten();
        }
        let mut snapshot = json!({"main":null,"sub":null,"mainByProvider":[],"subByProvider":[]});
        for (sub, key, by_provider) in [
            (false, "main", "mainByProvider"),
            (true, "sub", "subByProvider"),
        ] {
            let mut by_model = BTreeMap::<&str, Counts>::new();
            let mut aggregate = Counts::default();
            for (_, (model, counts)) in self
                .messages
                .iter()
                .filter(|((is_sub, _), _)| *is_sub == sub)
            {
                by_model.entry(model).or_default().add(*counts);
                aggregate.add(*counts);
            }
            if by_model.is_empty() {
                continue;
            }
            snapshot[key] = role_bucket(aggregate);
            snapshot[by_provider] = Value::Array(
                by_model
                    .into_iter()
                    .map(|(model, counts)| {
                        let mut row = role_bucket(counts);
                        row["providerId"] = json!(provider);
                        row["name"] = json!(name);
                        row["model"] = json!(model);
                        row
                    })
                    .collect(),
            );
        }
        Some(snapshot)
    }
}

fn role_bucket(counts: Counts) -> Value {
    json!({"inputTokens":counts.fresh,"outputTokens":counts.output,"cacheWrite":counts.write,"cacheRead":counts.read})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web2api_unsplit_usage_preserves_totals_without_claiming_fresh_or_cached_input() {
        let usage = json!({"usageSource":"gemini-web2api","breakdownKnown":false,
            "input_tokens":103_000,"output_tokens":500,"cache_read_input_tokens":0});
        let mut history = History::default();
        history.observe(
            &js::from_serde(&json!({"role":"assistant","usage":usage})),
            true,
        );
        let totals = js::to_serde(&history.total());
        assert_eq!(totals["breakdownKnown"], false);
        assert_eq!(totals["inputTokens"].as_f64(), Some(103_000.0));
        let role = role(&usage, "p", "Web2API", &json!("gemini")).unwrap();
        assert_eq!(role["main"]["inputTokens"], 103_000);
        assert_eq!(role["main"]["breakdownKnown"], false);
        assert_eq!(role["mainByProvider"][0]["usageSource"], "gemini-web2api");
        let mut bucket = Value::Null;
        update(&mut bucket, Counts::result(&usage).unwrap());
        assert_eq!(bucket["freshInputTokens"], 0);
        assert_eq!(bucket["breakdownKnown"], false);
        let known = json!({"input_tokens":250,"cache_read_input_tokens":5000,"output_tokens":10});
        update(&mut bucket, Counts::result(&known).unwrap());
        let window = Counts::from_bucket(&bucket).window();
        assert_eq!(window["consumedInputTokens"], 108_250);
        assert_eq!(window["unattributedInputTokens"], 103_000);
        assert_eq!(window["freshInputTokens"], 250);
        assert_eq!(window["cacheReadTokens"], 5000);
        assert_eq!(window["outputTokens"], 510);
    }
}
