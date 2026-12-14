//! Native CLI switching shares the session record transaction and the chat
//! transcript checkpoint used by history rotation.
use super::{lifecycle, question, turn_runtime};
use crate::app::App;
use multicc_core::{
    auth_runtime, chat_history_file, cli_switch, cli_switch_route, cli_switch_runtime, js,
    random_id,
};
use serde_json::{json, Value};
use std::path::Path;

/// The same canonical table session creation validates against. Listing lanes
/// here instead is how `agy` (and every other non-Claude/Codex lane) ended up
/// refused with a four-id error message.
fn supported_cli(cli: &str) -> bool {
    cli_switch::SUPPORTED_CHAT_CLIS.contains(&cli)
}

pub(super) const SOURCE: &str = "native_cli_switch";

pub(crate) async fn switch_cli(
    app: &App,
    id: &str,
    record: Value,
    body: Value,
) -> Result<(u16, Value), String> {
    let gate = cli_switch_runtime::plan(
        "manualGate",
        &json!({
            "exists":!record.is_null(),"session":record,"body":body,
            "supported":cli_switch::SUPPORTED_CHAT_CLIS
        }),
    )?;
    let action = gate["action"].as_str();
    if action == Some("respond") {
        return Ok((
            gate["status"]
                .as_u64()
                .and_then(|n| u16::try_from(n).ok())
                .unwrap_or(400),
            gate["body"].clone(),
        ));
    }
    let target = gate["targetCli"]
        .as_str()
        .ok_or("invalid CLI switch target")?
        .to_owned();
    let fresh = gate["fresh"] == true;
    // Probe the lane being switched to, not a fixed `codex`: `init_facts`
    // only reports availability for the record's own CLI, so probing `codex`
    // made every other lane look uninstalled.
    let (_, availability) = super::launch::init_facts(
        app,
        &js::JsValue::object(vec![("cli", js::JsValue::from(target.as_str()))]),
        None,
    )
    .await;
    if action == Some("noop") {
        return Ok((200, response(&record, "noop", &availability, fresh)?));
    }
    if availability[&target]["available"] != true {
        return Ok((
            400,
            json!({"error":format!("{target} CLI is not installed or not executable")}),
        ));
    }
    let (root, home, session) = (app.data_root.clone(), app.home_dir.clone(), id.to_owned());
    let expected = record;
    let updated = lifecycle::change_record(app, id, move |row, busy| {
        if *row != expected {
            return Err("cli_switch_changed".into());
        }
        if busy {
            let pending = &row["pendingConfiguration"];
            if pending["source"] == SOURCE && pending["cli"] == target && pending["fresh"] == fresh
            {
                return Ok(());
            }
            let mut draft = row.clone();
            draft["cli"] = json!(target);
            let mut pending = cli_switch_runtime::plan(
                "stageConfiguration",
                &json!({
                    "draft":draft,"fresh":fresh,"nowIso":now_iso()
                }),
            )?;
            pending["source"] = json!(SOURCE);
            row["pendingConfiguration"] = pending;
            return Ok(());
        }
        let snapshot = question::read(&root, &session, &js::from_serde(row))?;
        if turn_runtime::pending_writer(&snapshot.category).is_some() {
            return Err("writer_stop_unverified".into());
        }
        apply(&root, &home, &session, row, &target, fresh)
    })
    .await;
    let updated = match updated {
        Ok(row) => row,
        Err(error) if error == "cli_switch_changed" || error == "writer_stop_unverified" => {
            return Ok((409, json!({"error":error,"code":error})));
        }
        Err(error) => return Err(error),
    };
    let staged = updated["pendingConfiguration"]["source"] == SOURCE;
    if !staged {
        lifecycle::publish(app, id, switch_event(&updated, fresh)?);
    }
    Ok((
        200,
        response(
            &updated,
            if staged { "staged" } else { "switched" },
            &availability,
            fresh,
        )?,
    ))
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

pub(super) fn apply(
    root: &Path,
    home: &Path,
    id: &str,
    row: &mut Value,
    target: &str,
    fresh: bool,
) -> Result<(), String> {
    // A record may still spell its lane with a retired alias (`codex-exp`); the
    // handoff works on live ids so alias == live is the same lane, not a switch.
    let recorded = row["cli"].as_str().unwrap_or("claude").to_owned();
    let source = multicc_core::cli_capability::name_of(&recorded);
    if !supported_cli(target) || !supported_cli(&source) {
        return Err("native CLI handoff is unavailable for this lane".into());
    }
    if source == target && !fresh {
        row["pendingConfiguration"] = Value::Null;
        if recorded != target {
            row["cli"] = json!(target);
        }
        return Ok(());
    }
    if chat_history_file::safe_stem(id.encode_utf16()) != id {
        return Err("invalid CLI switch session id".into());
    }
    // 换车道后旧池子里的一次性升/降档提示不再成立，别让它留到将来切回智能池时突然生效。
    if let Some(map) = row.as_object_mut() {
        map.remove("smartTierNudge");
    }
    let now = json!(auth_runtime::now_ms());
    let mut states = row["cliStates"].as_object().cloned().unwrap_or_default();
    // Remembered state saved under an alias belongs to the live lane; the alias
    // entry is the promoted lane's, so it replaces a retired one-shot entry.
    for (alias, live) in multicc_core::cli_capability::ALIASES {
        if let Some(state) = states.shift_remove(*alias) {
            states.insert((*live).to_owned(), state);
        }
    }
    states.insert(
        source.clone(),
        cli_switch::active_state(
            row,
            &now,
            multicc_core::cli_capability::is_providerless(&source),
            &[],
        )?,
    );
    let existing = states
        .get(target)
        .filter(|state| state.is_object() && !fresh);
    let defaults = js::to_serde(
        &multicc_core::provider_defaults_store::ProviderDefaultsStore::open(
            root.join("provider-defaults.json"),
        )
        .snapshot(),
    );
    let defaults = cli_switch_runtime::plan(
        "defaults",
        &json!({"cli":target,"providerDefaults":defaults}),
    )?;
    let stored_provider = existing
        .and_then(|state| state["provider"].as_str())
        .map(str::to_owned);
    let target_id = existing
        .and_then(|state| {
            state["cliSessionId"]
                .as_str()
                .or_else(|| state["streamSessionId"].as_str())
        })
        .map(str::to_owned);
    let rollout = cli_switch_route::prepare(&cli_switch_route::Input {
        cli: target.to_owned(),
        logical_session_id: id.to_owned(),
        home_dir: home.to_owned(),
        native_session_id: target_id.clone(),
        from_provider_id: stored_provider.clone(),
        to_provider_id: stored_provider,
        fresh,
    })?;
    let exists = if matches!(target, "claude" | "claude-exp") {
        target_id
            .as_deref()
            .map(multicc_core::missing_resume_recovery::has_native_transcript)
    } else {
        rollout.native_session_exists
    };
    let activation = cli_switch::activate(&json!({
        "now": now, "fresh":fresh, "existing":existing, "defaults":defaults["fields"],
        "probeRan":exists.is_some(), "probeExists":exists, "currentEpoch":row["cliSwitchEpoch"],
        // Same facts the retired Node bridge injected: only resident lanes keep
        // `streaming`, and a vendor-auth lane never carries a provider over.
        "residentTarget":multicc_core::cli_capability::is_resident(target),
        "providerlessTarget":multicc_core::cli_capability::is_providerless(target),
        "kind":row["kind"],
    }))?;
    let record = js::from_serde(row);
    let path = chat_history_file::transcript_path(&root.join("chat_history"), id);
    let mut checkpoint = cli_switch::checkpoint_from_transcript(
        &path,
        Some(&record),
        None,
        cli_switch::DEFAULT_CHECKPOINT_MAX_MESSAGES,
        cli_switch::DEFAULT_CHECKPOINT_MAX_CHARS,
    )?;
    for (field, value) in [
        ("version", js::JsValue::Number(1.0)),
        ("createdAt", js::JsValue::from(now_iso())),
        ("fromCli", js::JsValue::from(source.as_str())),
        ("toCli", js::JsValue::from(target)),
    ] {
        multicc_core::quota_guard::set(&mut checkpoint, field, value);
    }
    let handoff = cli_switch_runtime::plan(
        "handoff",
        &json!({
            "id":random_id::prefixed_id("handoff").map_err(|error| error.to_string())?,
            "fromCli":source,"targetCli":target,"reused":activation["reused"],"checkpoint":js::to_serde(&checkpoint)
        }),
    )?;
    let fields = &activation["fields"];
    for key in [
        "cliSessionId",
        "model",
        "effort",
        "provider",
        "providerSelection",
        "subagent",
        "agent",
        "reportedModel",
        "streaming",
        "cliSwitchEpoch",
    ] {
        row[key] = fields[key].clone();
    }
    if let Some(workflow) = fields.get("claudeWorkflow") {
        row["claudeWorkflow"] = workflow.clone();
    }
    row["_streamSessionId"] = fields["streamSessionId"].clone();
    if matches!(target, "claude" | "claude-exp") && row["cliSessionId"].is_null() {
        row["cliSessionId"] =
            json!(random_id::random_uuid_v4().map_err(|error| error.to_string())?);
    }
    let mut entry = activation["entry"].clone();
    entry["cliSessionId"] = row["cliSessionId"].clone();
    states.insert(target.to_owned(), entry);
    row["cliStates"] = Value::Object(states);
    row["cli"] = json!(target);
    row["pendingCliHandoff"] = handoff;
    row["pendingConfiguration"] = Value::Null;
    row["nativePromptLedger"] = Value::Null;
    if let Some(ts) = row["taskState"].as_object_mut() {
        ts.insert("apiError".into(), Value::Null);
        if ts.get("runState").and_then(Value::as_str) == Some("error") {
            ts.insert("runState".into(), json!("idle"));
        }
        if ts.get("classifyState").and_then(Value::as_str) == Some("E") {
            ts.insert("classifyState".into(), Value::Null);
        }
    }
    Ok(())
}

/// Cross-CLI switch driven by an Auto Provider pool (`cliSwitch` enabled).
/// Preserves the shared `providerSelection` pool and keeps `provider = null`
/// so the destination lane continues routing from the same pool.
pub(super) fn apply_auto_switch(
    root: &Path,
    home: &Path,
    id: &str,
    row: &mut Value,
    target: &str,
    target_model: Option<&str>,
    target_effort: Option<&str>,
) -> Result<(), String> {
    let shared_selection = row["providerSelection"].clone();
    apply(root, home, id, row, target, false)?;
    row["providerSelection"] = shared_selection;
    row["provider"] = Value::Null;
    if let Some(model) = target_model.map(str::trim).filter(|m| !m.is_empty()) {
        row["model"] = json!(model);
    }
    if let Some(effort) = target_effort.map(str::trim).filter(|e| !e.is_empty()) {
        row["effort"] = json!(effort);
    }
    Ok(())
}

/// The per-lane summary with the vendor-auth lanes marked, as every other
/// producer of `cliStates` does (a providerless lane never carries a provider).
fn state_summary(row: &Value) -> Result<Value, String> {
    let providerless: Vec<String> = multicc_core::event_routes::client_clis()
        .into_iter()
        .filter(|cli| multicc_core::cli_capability::is_providerless(cli))
        .collect();
    cli_switch::state_summary(&json!({
        "cliStates":row["cliStates"],"providerlessClis":providerless
    }))
}

fn response(row: &Value, mode: &str, availability: &Value, fresh: bool) -> Result<Value, String> {
    let handoff = &row["pendingCliHandoff"];
    cli_switch_runtime::plan(
        "response",
        &json!({
            "mode":mode,"session":row,"cliStates":state_summary(row)?,
            "cliAvailability":availability,"pendingCliHandoff":cli_switch_runtime::plan("handoffSummary", &json!({"handoff":handoff}))?,
            "fromCli":handoff["fromCli"],"handoffId":handoff["id"],"reusedTarget":handoff["reusedTarget"],
            "fresh":fresh
        }),
    )
}

pub(super) fn switch_event(row: &Value, fresh: bool) -> Result<Value, String> {
    let handoff = &row["pendingCliHandoff"];
    cli_switch_runtime::plan(
        "switchEvent",
        &json!({
            "session":row,"targetCli":row["cli"],"fromCli":handoff["fromCli"],
            "handoffId":handoff["id"],"reused":handoff["reusedTarget"],"fresh":fresh,
            "cliStates":state_summary(row)?
        }),
    )
}
