//! Pure-Rust Voice Gateway record persistence (`__voice_gateway__`,
//! `__voice_gateway__<sha256>`, `__voice_router__`) and launch ticket registry.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;

use multicc_core::js::{self, JsString, JsValue as V};
use multicc_core::session_records::{iso_timestamp_now, RecordTables, SessionRecords};
use multicc_core::voice_gateway_routes::{directory_gateway_id, launch_token};
use serde_json::{json, Map, Value};

pub const GATEWAY_RECORD_TYPE: &str = "gateway";
pub const GATEWAY_KIND: &str = "qwen-audio";
pub const GATEWAY_PROVIDER: &str = "qwen-audio-agent";
pub const GLOBAL_VOICE_GATEWAY_ID: &str = "__voice_gateway__";
pub const GLOBAL_VOICE_ROUTER_ID: &str = "__voice_router__";
pub const VOICE_ROUTER_LABEL: &str = "🎙️ 实时语音 Router";

const DEFAULT_TTL_MS: i64 = 30 * 60 * 1000;
const MAX_TICKETS: usize = 64;

fn clean(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn as_serde(v: &V) -> Value {
    js::serde::to_serde(v)
}

fn is_global_gateway_value(record: &Value) -> bool {
    record.get("id").and_then(Value::as_str) == Some(GLOBAL_VOICE_GATEWAY_ID)
        && record.get("type").and_then(Value::as_str) == Some(GATEWAY_RECORD_TYPE)
        && record.get("gatewayKind").and_then(Value::as_str) == Some(GATEWAY_KIND)
}

fn is_fleet_gateway_value(record: &Value, directory_id: Option<&str>) -> bool {
    if record.get("type").and_then(Value::as_str) != Some(GATEWAY_RECORD_TYPE)
        || record.get("gatewayKind").and_then(Value::as_str) != Some(GATEWAY_KIND)
        || is_global_gateway_value(record)
    {
        return false;
    }
    match directory_id {
        Some(dir_id) if !dir_id.trim().is_empty() => {
            record.get("dirId").and_then(Value::as_str) == Some(dir_id.trim())
        }
        _ => true,
    }
}

fn is_voice_router_value(record: &Value) -> bool {
    record.get("id").and_then(Value::as_str) == Some(GLOBAL_VOICE_ROUTER_ID)
        && record.get("type").and_then(Value::as_str) == Some(GATEWAY_RECORD_TYPE)
        && record.get("kind").and_then(Value::as_str) == Some("chat")
}

fn normalize_timestamp(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => Value::String(s.clone()),
        Some(Value::Number(n)) => {
            if let Some(ms) = n.as_i64() {
                if let Some(dt) = chrono::DateTime::from_timestamp_millis(ms) {
                    return Value::String(dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                }
            }
            Value::Null
        }
        _ => Value::Null,
    }
}

fn resolve_commander(tables: &RecordTables, dir_id: &str) -> Result<String, String> {
    let target = dir_id.trim();
    if target.is_empty() {
        return Err("commander_not_found".to_string());
    }
    let mut matches: Vec<String> = tables
        .sessions
        .values()
        .map(as_serde)
        .filter(|rec| {
            rec.get("type").and_then(Value::as_str) == Some("commander")
                && rec.get("dirId").and_then(Value::as_str) == Some(target)
        })
        .map(|rec| clean(rec.get("id")))
        .filter(|id| !id.is_empty())
        .collect();
    matches.sort();
    match matches.len() {
        0 => Err("commander_not_found".to_string()),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err("commander_ambiguous".to_string()),
    }
}

fn fleet_records_for_directory(tables: &RecordTables, dir_id: &str) -> Vec<Value> {
    let mut matches: Vec<Value> = tables
        .sessions
        .values()
        .map(as_serde)
        .filter(|rec| is_fleet_gateway_value(rec, Some(dir_id)))
        .collect();
    matches.sort_by_key(|a| clean(a.get("id")));
    matches
}

fn resolve_fleet_gateway(
    tables: &RecordTables,
    dir_id: &str,
) -> Result<Value, (String, Option<Value>)> {
    let dir_id = dir_id.trim();
    if dir_id.is_empty() {
        return Err(("directory_required".to_string(), None));
    }
    let matches = fleet_records_for_directory(tables, dir_id);
    if matches.is_empty() {
        return Err(("voice_gateway_not_found".to_string(), None));
    }
    if matches.len() > 1 {
        let ids = Value::Array(
            matches
                .iter()
                .map(|m| Value::String(clean(m.get("id"))))
                .collect(),
        );
        return Err(("voice_gateway_ambiguous".to_string(), Some(ids)));
    }
    Ok(matches.into_iter().next().unwrap())
}

fn fleet_binding_state(
    tables: &RecordTables,
    gateway: &Value,
) -> (bool, Option<String>, Option<String>) {
    let dir_id = clean(gateway.get("dirId"));
    if dir_id.is_empty() {
        return (false, Some("voice_gateway_not_found".to_string()), None);
    }
    if let Err((code, _)) = resolve_fleet_gateway(tables, &dir_id) {
        return (false, Some(code), None);
    }
    let commander = match resolve_commander(tables, &dir_id) {
        Ok(id) => id,
        Err(code) => return (false, Some(code), None),
    };
    let bound = clean(gateway.get("commanderSessionId"));
    if bound != commander {
        return (
            false,
            Some("commander_binding_stale".to_string()),
            Some(commander),
        );
    }
    if gateway.get("enabled").and_then(Value::as_bool) != Some(true) {
        return (
            false,
            Some("voice_gateway_disabled".to_string()),
            Some(commander),
        );
    }
    (true, None, Some(commander))
}

fn fleet_gateway_dto(tables: &RecordTables, gateway: &Value) -> Value {
    let (ready, code, canonical) = fleet_binding_state(tables, gateway);
    let commander_label = canonical
        .as_deref()
        .and_then(|id| tables.sessions.get(&JsString::from_rust_str(id)))
        .map(as_serde)
        .and_then(|rec| rec.get("label").and_then(Value::as_str).map(str::to_owned));
    json!({
        "id": clean(gateway.get("id")),
        "directoryId": clean(gateway.get("dirId")),
        "type": "voice_gateway",
        "provider": GATEWAY_PROVIDER,
        "enabled": gateway.get("enabled").and_then(Value::as_bool) == Some(true),
        "commanderSessionId": gateway.get("commanderSessionId").cloned().unwrap_or(Value::Null),
        "commanderLabel": commander_label,
        "binding": {
            "ready": ready,
            "code": code,
            "canonicalCommanderSessionId": canonical,
        },
        "createdAt": normalize_timestamp(gateway.get("createdAt")),
        "updatedAt": normalize_timestamp(gateway.get("updatedAt")),
    })
}

pub fn global_gateway_dto(record: Option<&Value>) -> Value {
    let Some(record) = record else {
        return json!({
            "id": GLOBAL_VOICE_GATEWAY_ID,
            "scope": "global",
            "type": "voice_gateway",
            "provider": GATEWAY_PROVIDER,
            "configured": false,
            "enabled": false,
            "createdAt": Value::Null,
            "updatedAt": Value::Null,
        });
    };
    json!({
        "id": GLOBAL_VOICE_GATEWAY_ID,
        "scope": "global",
        "type": "voice_gateway",
        "provider": GATEWAY_PROVIDER,
        "configured": true,
        "enabled": record.get("enabled").and_then(Value::as_bool) == Some(true),
        "createdAt": normalize_timestamp(record.get("createdAt")),
        "updatedAt": normalize_timestamp(record.get("updatedAt")),
    })
}

pub fn read_global_gateway(records: &SessionRecords) -> Option<Value> {
    records
        .read(|tables| {
            tables
                .sessions
                .get(&JsString::from_rust_str(GLOBAL_VOICE_GATEWAY_ID))
                .map(as_serde)
                .filter(is_global_gateway_value)
        })
        .ok()
        .flatten()
}

pub fn has_global_gateway(records: &SessionRecords) -> bool {
    read_global_gateway(records).is_some()
}

pub fn is_global_gateway_enabled(records: &SessionRecords) -> bool {
    read_global_gateway(records).and_then(|rec| rec.get("enabled").and_then(Value::as_bool))
        == Some(true)
}

pub fn global_get(records: &SessionRecords, base_url: &str) -> Value {
    let (gateway, legacy) = records
        .read(|tables| {
            let global = tables
                .sessions
                .get(&JsString::from_rust_str(GLOBAL_VOICE_GATEWAY_ID))
                .map(as_serde)
                .filter(is_global_gateway_value);
            let mut fleets: Vec<Value> = tables
                .sessions
                .values()
                .map(as_serde)
                .filter(|rec| is_fleet_gateway_value(rec, None))
                .collect();
            fleets.sort_by_key(|a| clean(a.get("id")));
            let legacy_dtos: Vec<Value> = fleets
                .iter()
                .map(|rec| fleet_gateway_dto(tables, rec))
                .collect();
            (global_gateway_dto(global.as_ref()), legacy_dtos)
        })
        .unwrap_or_else(|_| (global_gateway_dto(None), Vec::new()));
    json!({
        "gateway": gateway,
        "legacy": legacy,
        "baseUrl": base_url,
    })
}

fn validate_put_options(options: &Value) -> Result<Option<bool>, &'static str> {
    let Some(obj) = options.as_object() else {
        return Ok(None);
    };
    if obj.contains_key("commanderSessionId") {
        return Err("commander_binding_is_host_owned");
    }
    if let Some(provider) = obj.get("provider") {
        let valid = provider
            .as_str()
            .map(str::trim)
            .is_some_and(|p| p == GATEWAY_PROVIDER);
        if !valid {
            return Err("voice_gateway_provider_invalid");
        }
    }
    if let Some(enabled) = obj.get("enabled") {
        match enabled.as_bool() {
            Some(flag) => Ok(Some(flag)),
            None => Err("voice_gateway_enabled_invalid"),
        }
    } else {
        Ok(None)
    }
}

pub fn ensure_voice_router(records: &SessionRecords, router_cwd: &PathBuf) -> Result<(), String> {
    let _ = std::fs::create_dir_all(router_cwd);
    let existing = records
        .session(&JsString::from_rust_str(GLOBAL_VOICE_ROUTER_ID))
        .map_err(|_| "voice_router_not_provisioned".to_string())?;
    if let Some(rec) = existing {
        let val = as_serde(&rec);
        if is_voice_router_value(&val) {
            return Ok(());
        }
        return Err("voice_router_id_conflict".to_string());
    }
    let stamp = iso_timestamp_now();
    let cwd_str = router_cwd.to_string_lossy().into_owned();
    let result = records.mutate("voice.router-provision", |tables| {
        let key = JsString::from_rust_str(GLOBAL_VOICE_ROUTER_ID);
        if let Some(collision) = tables.sessions.get(&key) {
            let val = as_serde(collision);
            if is_voice_router_value(&val) {
                return Ok(());
            }
            return Err("voice_router_id_conflict".to_string());
        }
        let rec = json!({
            "id": GLOBAL_VOICE_ROUTER_ID,
            "type": GATEWAY_RECORD_TYPE,
            "kind": "chat",
            "cli": "claude",
            "cliSessionId": Value::Null,
            "dirId": Value::Null,
            "label": VOICE_ROUTER_LABEL,
            "cwd": cwd_str,
            "createdAt": stamp,
            "updatedAt": stamp,
        });
        tables.sessions.insert(js::serde::from_serde(&rec))?;
        Ok(())
    });
    match result {
        Ok(()) => Ok(()),
        Err(err) if err.contains("voice_router_id_conflict") => {
            Err("voice_router_id_conflict".to_string())
        }
        Err(_) => Err("voice_router_not_provisioned".to_string()),
    }
}

pub fn global_put(
    records: &SessionRecords,
    options: &Value,
    router_cwd: &PathBuf,
) -> Result<(bool, Value), String> {
    let enabled_opt = validate_put_options(options).map_err(str::to_owned)?;
    let stamp = iso_timestamp_now();
    let (created, stored) = records
        .mutate("voice.gateway-global-put", |tables| {
            let key = JsString::from_rust_str(GLOBAL_VOICE_GATEWAY_ID);
            let existing = tables.sessions.get(&key).map(as_serde);
            if let Some(ref rec) = existing {
                if !is_global_gateway_value(rec) {
                    return Err("voice_gateway_id_conflict".to_string());
                }
            }
            let created = existing.is_none();
            let prev_enabled = existing
                .as_ref()
                .and_then(|r| r.get("enabled").and_then(Value::as_bool))
                .unwrap_or(true);
            let enabled = enabled_opt.unwrap_or(prev_enabled);
            let created_at = existing
                .as_ref()
                .and_then(|r| r.get("createdAt").cloned())
                .filter(|v| !v.is_null())
                .unwrap_or_else(|| Value::String(stamp.clone()));
            let next = json!({
                "id": GLOBAL_VOICE_GATEWAY_ID,
                "type": GATEWAY_RECORD_TYPE,
                "gatewayKind": GATEWAY_KIND,
                "provider": GATEWAY_PROVIDER,
                "scope": "global",
                "enabled": enabled,
                "createdAt": created_at,
                "updatedAt": stamp,
            });
            tables.sessions.insert(js::serde::from_serde(&next))?;
            Ok((created, next))
        })
        .map_err(|err| {
            if err.contains("voice_gateway_id_conflict") {
                "voice_gateway_id_conflict".to_string()
            } else {
                err
            }
        })?;

    if stored.get("enabled").and_then(Value::as_bool) == Some(true) {
        ensure_voice_router(records, router_cwd)?;
    }

    Ok((created, global_gateway_dto(Some(&stored))))
}

pub fn global_remove(records: &SessionRecords) -> Result<(), String> {
    records
        .mutate("voice.gateway-global-remove", |tables| {
            let key = JsString::from_rust_str(GLOBAL_VOICE_GATEWAY_ID);
            let Some(existing) = tables.sessions.get(&key).map(as_serde) else {
                return Err("voice_gateway_not_found".to_string());
            };
            if !is_global_gateway_value(&existing) {
                return Err("voice_gateway_not_found".to_string());
            }
            tables.sessions.remove(&key);
            Ok(())
        })
        .map_err(|err| {
            if err.contains("voice_gateway_not_found") {
                "voice_gateway_not_found".to_string()
            } else {
                err
            }
        })
}

// ── Legacy Fleet gateway CRUD ──────────────────────────────────────────────

pub fn launch_descriptor(gateway_bin: &str, base_url: &str) -> Value {
    json!({
        "command": gateway_bin,
        "script": "voice-acp-agent",
        "baseUrl": base_url,
    })
}

pub fn fleet_list(records: &SessionRecords) -> Vec<Value> {
    records
        .read(|tables| {
            let mut fleets: Vec<Value> = tables
                .sessions
                .values()
                .map(as_serde)
                .filter(|rec| is_fleet_gateway_value(rec, None))
                .collect();
            fleets.sort_by_key(|a| clean(a.get("id")));
            fleets
                .iter()
                .map(|rec| fleet_gateway_dto(tables, rec))
                .collect()
        })
        .unwrap_or_default()
}

pub fn fleet_inspect(
    records: &SessionRecords,
    dir_id: &str,
) -> Result<Value, (String, Option<Value>)> {
    let tables = records.snapshot().map_err(|e| (e, None))?;
    let dir_key = JsString::from_rust_str(dir_id.trim());
    if tables.directories.get(&dir_key).is_none() {
        return Err(("directory_not_found".to_string(), None));
    }
    let gateway = resolve_fleet_gateway(&tables, dir_id)?;
    Ok(fleet_gateway_dto(&tables, &gateway))
}

pub fn fleet_ensure(
    records: &SessionRecords,
    dir_id: &str,
    options: &Value,
) -> Result<(bool, Value), (String, Option<Value>)> {
    let enabled_opt = validate_put_options(options).map_err(|c| (c.to_string(), None))?;
    let dir_id = dir_id.trim().to_string();
    let stamp = iso_timestamp_now();
    let gw_id = directory_gateway_id(&dir_id);
    let mut created_out = false;
    let mut dto_out = Value::Null;
    let mut rejection: Option<(String, Option<Value>)> = None;

    let res = records.mutate("voice.gateway-fleet-ensure", |tables| {
        let dir_key = JsString::from_rust_str(&dir_id);
        if tables.directories.get(&dir_key).is_none() {
            rejection = Some(("directory_not_found".to_string(), None));
            return Err("rejected".to_string());
        }
        let matches = fleet_records_for_directory(tables, &dir_id);
        if matches.len() > 1 {
            let ids = Value::Array(
                matches
                    .iter()
                    .map(|m| Value::String(clean(m.get("id"))))
                    .collect(),
            );
            rejection = Some(("voice_gateway_ambiguous".to_string(), Some(ids)));
            return Err("rejected".to_string());
        }
        let commander_id = match resolve_commander(tables, &dir_id) {
            Ok(id) => id,
            Err(code) => {
                rejection = Some((code, None));
                return Err("rejected".to_string());
            }
        };
        let existing = matches.into_iter().next();
        let target_id = existing
            .as_ref()
            .map(|r| clean(r.get("id")))
            .unwrap_or_else(|| gw_id.clone());
        let key = JsString::from_rust_str(&target_id);
        if existing.is_none() && tables.sessions.get(&key).is_some() {
            rejection = Some(("voice_gateway_id_conflict".to_string(), None));
            return Err("rejected".to_string());
        }
        let created = existing.is_none();
        let prev_enabled = existing
            .as_ref()
            .and_then(|r| r.get("enabled").and_then(Value::as_bool))
            .unwrap_or(true);
        let enabled = enabled_opt.unwrap_or(prev_enabled);
        let created_at = existing
            .as_ref()
            .and_then(|r| r.get("createdAt").cloned())
            .filter(|v| !v.is_null())
            .unwrap_or_else(|| Value::String(stamp.clone()));
        let next = json!({
            "id": target_id,
            "type": GATEWAY_RECORD_TYPE,
            "gatewayKind": GATEWAY_KIND,
            "provider": GATEWAY_PROVIDER,
            "dirId": dir_id,
            "commanderSessionId": commander_id,
            "enabled": enabled,
            "createdAt": created_at,
            "updatedAt": stamp,
        });
        tables.sessions.insert(js::serde::from_serde(&next))?;
        created_out = created;
        dto_out = fleet_gateway_dto(tables, &next);
        Ok(())
    });

    if let Some(err) = rejection {
        return Err(err);
    }
    res.map_err(|e| (e, None))?;
    Ok((created_out, dto_out))
}

pub fn fleet_remove(
    records: &SessionRecords,
    dir_id: &str,
) -> Result<(String, String), (String, Option<Value>)> {
    let dir_id = dir_id.trim().to_string();
    let mut rejection: Option<(String, Option<Value>)> = None;
    let mut removed_id = String::new();
    let res = records.mutate("voice.gateway-fleet-remove", |tables| {
        let dir_key = JsString::from_rust_str(&dir_id);
        if tables.directories.get(&dir_key).is_none() {
            rejection = Some(("directory_not_found".to_string(), None));
            return Err("rejected".to_string());
        }
        let existing = match resolve_fleet_gateway(tables, &dir_id) {
            Ok(gw) => gw,
            Err(err) => {
                rejection = Some(err);
                return Err("rejected".to_string());
            }
        };
        removed_id = clean(existing.get("id"));
        let key = JsString::from_rust_str(&removed_id);
        tables.sessions.remove(&key);
        Ok(())
    });
    if let Some(err) = rejection {
        return Err(err);
    }
    res.map_err(|e| (e, None))?;
    Ok((removed_id, dir_id))
}

// ── Launch Ticket Registry ─────────────────────────────────────────────────

#[derive(Debug, Clone)]
struct Ticket {
    scope: String,
    source_session_id: Option<String>,
    created_at_ms: i64,
    expires_at_ms: i64,
}

pub struct LaunchRegistry {
    tickets: Mutex<BTreeMap<String, Ticket>>,
}

impl Default for LaunchRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LaunchRegistry {
    pub fn new() -> Self {
        Self {
            tickets: Mutex::new(BTreeMap::new()),
        }
    }

    fn sweep(tickets: &mut BTreeMap<String, Ticket>, now_ms: i64) {
        tickets.retain(|_, t| t.expires_at_ms > now_ms);
        while tickets.len() > MAX_TICKETS {
            if let Some(oldest_key) = tickets
                .iter()
                .min_by_key(|(_, t)| t.created_at_ms)
                .map(|(k, _)| k.clone())
            {
                tickets.remove(&oldest_key);
            } else {
                break;
            }
        }
    }

    fn resolve_context(
        tables: &RecordTables,
        scope: &str,
        source_session_id: Option<&str>,
    ) -> Result<Value, String> {
        let mut context = if scope == "chat" {
            let id = source_session_id.unwrap_or("").trim();
            if id.is_empty() {
                return Err("voice_launch_source_required".to_string());
            }
            let Some(rec_v) = tables.sessions.get(&JsString::from_rust_str(id)) else {
                return Err("voice_launch_source_not_found".to_string());
            };
            let rec = as_serde(rec_v);
            let rec_type = clean(rec.get("type"));
            if rec_type == "aux" || rec_type == "gateway" {
                return Err("voice_launch_source_not_addressable".to_string());
            }
            if clean(rec.get("kind")) != "chat" {
                return Err("voice_launch_source_not_chat".to_string());
            }
            let dir_id = clean(rec.get("dirId"));
            let Some(dir_v) = (!dir_id.is_empty())
                .then(|| tables.directories.get(&JsString::from_rust_str(&dir_id)))
                .flatten()
            else {
                return Err("voice_launch_directory_not_found".to_string());
            };
            let dir = as_serde(dir_v);
            let dir_label = {
                let l = clean(dir.get("label"));
                if l.is_empty() {
                    clean(dir.get("name"))
                } else {
                    l
                }
            };
            let cwd = {
                let p = clean(dir.get("path"));
                if p.is_empty() {
                    clean(dir.get("cwd"))
                } else {
                    p
                }
            };
            let display = {
                let l = clean(rec.get("label"));
                if l.is_empty() {
                    id.to_string()
                } else {
                    l
                }
            };
            json!({
                "scope": "chat",
                "sourceSessionId": id,
                "targetSessionId": id,
                "directoryId": dir_id,
                "directoryLabel": dir_label,
                "cwd": cwd,
                "commanderSessionId": Value::Null,
                "display": display,
            })
        } else {
            let Some(router_v) = tables
                .sessions
                .get(&JsString::from_rust_str(GLOBAL_VOICE_ROUTER_ID))
            else {
                return Err("voice_router_not_provisioned".to_string());
            };
            let router = as_serde(router_v);
            if !is_voice_router_value(&router) {
                return Err("voice_router_id_conflict".to_string());
            }
            let dir_id = router.get("dirId").cloned().unwrap_or(Value::Null);
            json!({
                "scope": "global",
                "sourceSessionId": Value::Null,
                "targetSessionId": GLOBAL_VOICE_ROUTER_ID,
                "directoryId": dir_id,
                "directoryLabel": "",
                "cwd": "",
                "commanderSessionId": Value::Null,
                "display": "全局语音",
            })
        };

        if let Some(dir_id) = context.get("directoryId").and_then(Value::as_str) {
            if !dir_id.is_empty() {
                match resolve_commander(tables, dir_id) {
                    Ok(cmd_id) => {
                        context["commanderSessionId"] = Value::String(cmd_id);
                        context["commanderCode"] = Value::Null;
                    }
                    Err(code) => {
                        context["commanderSessionId"] = Value::Null;
                        context["commanderCode"] = Value::String(code);
                    }
                }
            }
        }
        Ok(context)
    }

    pub fn issue(
        &self,
        records: &SessionRecords,
        source_session_id: Option<&str>,
    ) -> Result<(Value, String), String> {
        let now_ms = crate::app::now_ms();
        let source = source_session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let scope = if source.is_some() { "chat" } else { "global" };
        let tables = records
            .snapshot()
            .map_err(|_| "voice_router_not_provisioned".to_string())?;
        let context = Self::resolve_context(&tables, scope, source.as_deref())?;
        let id = launch_token().map_err(|_| "voice_launch_id_unavailable".to_string())?;
        let expires_at_ms = now_ms + DEFAULT_TTL_MS;
        let expires_at_iso = chrono::DateTime::from_timestamp_millis(expires_at_ms)
            .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_else(iso_timestamp_now);
        let target_session_id = clean(context.get("targetSessionId"));
        let display = clean(context.get("display"));
        let ticket = Ticket {
            scope: scope.to_string(),
            source_session_id: source,
            created_at_ms: now_ms,
            expires_at_ms,
        };
        {
            let mut map = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
            Self::sweep(&mut map, now_ms);
            map.insert(id.clone(), ticket);
        }
        let mut launch_obj = Map::new();
        launch_obj.insert("id".into(), Value::String(id));
        launch_obj.insert("scope".into(), Value::String(scope.to_string()));
        launch_obj.insert("display".into(), Value::String(display));
        launch_obj.insert("expiresAt".into(), Value::String(expires_at_iso));
        Ok((Value::Object(launch_obj), target_session_id))
    }

    pub fn resolve(&self, records: &SessionRecords, launch_id: &str) -> Result<Value, String> {
        let id = launch_id.trim();
        if id.is_empty() {
            return Err("voice_launch_required".to_string());
        }
        let now_ms = crate::app::now_ms();
        let ticket = {
            let mut map = self.tickets.lock().unwrap_or_else(|e| e.into_inner());
            let Some(found) = map.get(id).cloned() else {
                return Err("voice_launch_unknown".to_string());
            };
            if found.expires_at_ms <= now_ms {
                map.remove(id);
                return Err("voice_launch_expired".to_string());
            }
            found
        };
        let tables = records
            .snapshot()
            .map_err(|_| "voice_router_not_provisioned".to_string())?;
        Self::resolve_context(&tables, &ticket.scope, ticket.source_session_id.as_deref())
    }

    pub fn revoke(&self, launch_id: &str) {
        let id = launch_id.trim();
        if id.is_empty() {
            return;
        }
        if let Ok(mut map) = self.tickets.lock() {
            map.remove(id);
        }
    }
}
