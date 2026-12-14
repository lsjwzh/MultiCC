//! Bulk provider changes use the session lifecycle PATCH owner and recheck
//! the durable references before deleting a route or revoking its shares.
use std::{collections::HashSet, path::Path, sync::Arc};

use multicc_core::{
    js::{
        self,
        serde::{js_string, truthy},
    },
    provider_catalog_snapshot,
    provider_defaults_store::ProviderDefaultsStore,
    provider_registry as rules, provider_routing, provider_store,
    public_safety::public_error,
};
use serde_json::{json, Value};

use super::{records, App};
use crate::ws_chat_native::lifecycle;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn label(row: &Value, keys: &[&str], fallback: &str) -> String {
    let name = keys
        .iter()
        .find_map(|key| row.get(key).filter(|v| truthy(v)).map(js_string))
        .unwrap_or_default();
    let name = name
        .split(|c: char| c.is_control() || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if name.is_empty() {
        fallback.to_string()
    } else {
        js::string::utf16_prefix(&name, 120)
    }
}

pub(in crate::app) fn matches_cli(profile: &Value, kind: &str) -> bool {
    let cli = profile["cli"].as_str().or(Some("claude"));
    rules::reference_cli_spans_pools(cli) || rules::reference_app_type_for_cli(cli) == Some(kind)
}

fn desired(row: &Value) -> Value {
    let mut view = row.clone();
    if let Some(profile) = row["pendingConfiguration"]["profile"].as_object() {
        if let Some(view) = view.as_object_mut() {
            view.extend(profile.clone());
            if let Some(cli) = row["pendingConfiguration"]["cli"].as_str() {
                view.insert("cli".into(), json!(cli));
            }
        }
    }
    view
}

fn auto_candidates(view: &Value) -> Option<&[Value]> {
    if view["providerSelection"]["mode"] == "auto" {
        view["providerSelection"]["candidates"]
            .as_array()
            .map(Vec::as_slice)
    } else {
        None
    }
}

pub(in crate::app) fn fields(view: &Value, id: &str) -> [(&'static str, bool); 3] {
    [
        ("main", view["provider"] == id),
        (
            "auto_candidate",
            auto_candidates(view)
                .is_some_and(|rows| rows.iter().any(|row| row["providerId"] == id)),
        ),
        ("subagent", view["subagent"]["providerId"] == id),
    ]
}

fn session_ref(kind: &str, row: &Value) -> Value {
    json!({"kind":kind,"sessionId":row["id"],"sessionName":label(row, &["name","label"], text(row, "id"))})
}

fn session_references(sessions: &[Value], kind: &str, id: &str) -> Vec<Value> {
    let mut refs = Vec::new();
    for row in sessions.iter().filter(|row| row["id"].as_str().is_some()) {
        let future = desired(row);
        for ((role, current), (_, pending)) in fields(row, id).into_iter().zip(fields(&future, id))
        {
            if (current && matches_cli(row, kind)) || (pending && matches_cli(&future, kind)) {
                refs.push(session_ref(role, row));
            }
        }
        let active_cli = row["cli"].as_str().unwrap_or("claude");
        for (cli, profile) in row["cliStates"].as_object().into_iter().flatten() {
            if cli == active_cli {
                continue;
            }
            let cli = Some(cli.as_str());
            if (rules::reference_cli_spans_pools(cli)
                || rules::reference_app_type_for_cli(cli) == Some(kind))
                && fields(profile, id).iter().any(|(_, matched)| *matched)
            {
                let mut reference = session_ref("cli_state", row);
                reference["cli"] = json!(cli);
                refs.push(reference);
            }
        }
    }
    refs
}

fn defaults(file: &Path) -> Result<ProviderDefaultsStore, String> {
    if provider_store::read(file)?.is_some_and(|value| !value.is_object()) {
        return Err("invalid provider defaults".into());
    }
    let store = ProviderDefaultsStore::open(file.to_owned());
    store.assert_readable()?;
    Ok(store)
}

fn aux_protocol(aux: &Value) -> &str {
    aux["protocol"]
        .as_str()
        .filter(|protocol| !protocol.is_empty())
        .unwrap_or(if aux["cli"] == "codex" {
            "openai"
        } else {
            "anthropic"
        })
}

fn aux_references(aux: &Value, kind: &str, id: &str) -> bool {
    aux["providerId"] == id && rules::reference_aux_app_type(Some(aux_protocol(aux))) == kind
}

async fn references(
    app: &App,
    sessions: &[Value],
    kind: &str,
    id: &str,
) -> Result<Vec<Value>, String> {
    if !rules::reference_target_is_poolable(kind, id) {
        return Ok(vec![]);
    }
    let mut refs = session_references(sessions, kind, id);
    let root = app.data_root.clone();
    let (kind, id) = (kind.to_string(), id.to_string());
    tokio::task::spawn_blocking(move || {
        let defaults = js::to_serde(&defaults(&root.join("provider-defaults.json"))?.snapshot());
        if defaults[&kind] == id {
            refs.push(json!({"kind":"default","cli":kind}));
        }
        if defaults["subagent"][&kind]["providerId"] == id {
            refs.push(json!({"kind":"subagent_default","cli":kind}));
        }
        let aux = provider_store::read(&root.join("aux-config.json"))?.unwrap_or_default();
        if aux_references(&aux, &kind, &id) {
            refs.push(json!({"kind":"aux","protocol":aux_protocol(&aux)}));
        }
        let file = root.join("providers.json");
        let providers = provider_store::records(&provider_store::read(&file)?)?;
        for row in providers.iter().filter(|row| row["appType"] == kind && row["id"] != id) {
            if row["virtual"]["members"].as_array().is_some_and(|members| members.iter().any(|member| member["id"] == id)) {
                refs.push(json!({"kind":"virtual_member","providerId":row["id"],"providerName":row["name"]}));
            }
        }
        Ok(refs)
    }).await.map_err(|_| "provider reference read failed")?
}

pub(in crate::app) fn detach_patch(view: &Value, id: &str) -> (Value, Option<Value>) {
    let mut patch = json!({});
    let mut fallback = None;
    if let Some(candidates) =
        auto_candidates(view).filter(|rows| rows.iter().any(|row| row["providerId"] == id))
    {
        let kept: Vec<_> = candidates
            .iter()
            .filter(|row| truthy(row) && row["providerId"] != id)
            .cloned()
            .collect();
        let enabled: Vec<_> = kept.iter().filter(|row| row["enabled"] != false).collect();
        let first = enabled.first();
        let manual = json!({"providerSelection":null,
            "provider":first.map(|row| &row["providerId"]),
            "model":first.map(|row| &row["model"])});
        if rules::detach_keeps_auto(enabled.len()) {
            let mut selection = view["providerSelection"].clone();
            selection["candidates"] = json!(kept);
            selection["maxAttempts"] = json!(rules::detach_max_attempts(enabled.len()));
            patch["providerSelection"] = selection;
            if view["provider"] == id {
                patch["provider"] = manual["provider"].clone();
                patch["model"] = manual["model"].clone();
            }
            fallback = Some(manual);
        } else {
            patch = manual;
        }
    } else if view["provider"] == id {
        patch["provider"] = Value::Null;
        patch["model"] = Value::Null;
    }
    if view["subagent"]["providerId"] == id {
        patch["subagent"] = Value::Null;
        if let Some(fallback) = &mut fallback {
            fallback["subagent"] = Value::Null;
        }
    }
    (patch, fallback)
}

fn patch_error(error: &str) -> String {
    let error = error
        .strip_prefix("HTTP:")
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(_, body)| serde_json::from_str::<Value>(body).ok())
        .and_then(|value| value["error"].as_str().map(str::to_owned))
        .unwrap_or_else(|| error.to_string());
    public_error(Some(&error), "session patch rejected")
}

async fn apply_detach(app: &App, row: &Value, kind: &str, id: &str) -> Result<Value, String> {
    let session_id = text(row, "id");
    super::super::session_routes::detach_provider_session(app, session_id, kind, id).await
}

async fn detach_saved_cli(app: &App, reference: &Value, id: &str) -> Result<(), String> {
    let cli = text(reference, "cli").to_owned();
    let id = id.to_owned();
    // Saved lanes always belong to a non-active CLI (the active CLI surfaces
    // as a role reference instead), so clearing one while the session is
    // mid-turn on another CLI is safe; the edit serializes with turn state
    // writes through the session lock. Task execution slots hold lanes the
    // same way, so detach goes through the internal-slot variant.
    lifecycle::change_internal_slot_record(app, text(reference, "sessionId"), move |row, _busy| {
        if row["cli"].as_str().unwrap_or("claude") == cli
            || matches!(row["type"].as_str(), Some("aux" | "gateway"))
        {
            return Err("session configuration changed".into());
        }
        if let Some(profile) = row["cliStates"].get_mut(&cli) {
            let (patch, _) = detach_patch(profile, &id);
            if let (Some(state), Value::Object(fields)) = (profile.as_object_mut(), patch) {
                state.extend(fields);
            }
        }
        Ok(())
    })
    .await?;
    Ok(())
}

async fn clear_setting(app: &App, reference: &Value, kind: &str, id: &str) -> Result<bool, String> {
    let root = app.data_root.clone();
    let (kind, id, effect) = (
        kind.to_string(),
        id.to_string(),
        text(reference, "kind").to_string(),
    );
    tokio::task::spawn_blocking(move || {
        if matches!(effect.as_str(), "default" | "subagent_default") {
            let file = root.join("provider-defaults.json");
            let _lock = provider_store::lock(&file)?;
            let mut defaults = defaults(&file)?;
            if effect == "subagent_default" {
                let mut subagent = js::to_serde(&defaults.get("subagent"));
                if subagent[&kind]["providerId"] != id {
                    return Ok(false);
                }
                subagent[&kind] = Value::Null;
                defaults.set("subagent", js::from_serde(&subagent));
            } else {
                if js::to_serde(&defaults.get(&kind)) != id {
                    return Ok(false);
                }
                defaults.set(&kind, js::JsValue::Null);
            }
            defaults.commit(defaults.snapshot())?;
            return Ok(true);
        }
        let file = root.join("aux-config.json");
        let _lock = provider_store::lock(&file)?;
        let mut aux = provider_store::read(&file)?.unwrap_or_default();
        if !aux_references(&aux, &kind, &id) {
            return Ok(false);
        }
        aux["providerId"] = Value::Null;
        aux["model"] = Value::Null;
        provider_store::atomic_write(&file, &aux)?;
        Ok(true)
    })
    .await
    .map_err(|_| "provider reference update failed")?
}

pub(super) async fn delete(
    app: &Arc<App>,
    kind: &str,
    id: &str,
    force: bool,
) -> Result<(u16, Value), String> {
    let _provider_writer = app.providers_write.lock().await;
    let _session_writer = app.session_routes_write.lock().await;
    let sessions = lifecycle::read_records(app).await?;
    let rows = sessions.as_array().ok_or("invalid session records")?;
    let found = references(app, rows, kind, id).await?;
    // Force delete auto-clears presets and saved lanes; it stays unavailable
    // only where nothing can be rewritten automatically: virtual pool
    // members, and system (aux/gateway) sessions. Task execution slots are
    // regular chat records — a lane held there detaches like any other.
    let forceable = !found.iter().any(|r| {
        r["kind"] == "virtual_member"
            || r["sessionId"].as_str().is_some_and(|id| {
                rows.iter().any(|row| {
                    row["id"] == id && matches!(row["type"].as_str(), Some("aux" | "gateway"))
                })
            })
    });
    let plan = rules::plan_delete(found.len(), force, forceable);
    if plan == rules::DeletePlan::InUse {
        return Ok((
            409,
            rules::provider_in_use_response(&json!(found), forceable),
        ));
    }
    let mut detached = Vec::new();
    let mut failed = Vec::new();
    let mut seen = HashSet::new();
    for reference in &found {
        if reference["kind"] == "cli_state" {
            match detach_saved_cli(app, reference, id).await {
                Ok(()) => detached.push(reference.clone()),
                Err(error) => {
                    let mut effect = reference.clone();
                    effect["error"] = json!(patch_error(&error));
                    failed.push(effect);
                }
            }
            continue;
        }
        let Some(id_ref) = reference["sessionId"]
            .as_str()
            .filter(|id| seen.insert(*id))
        else {
            continue;
        };
        let Some(row) = rows.iter().find(|row| row["id"] == id_ref) else {
            continue;
        };
        let mut effect = session_ref("session", row);
        match apply_detach(app, row, kind, id).await {
            Ok(result) => {
                effect["deferred"] = json!(result["deferred"] == true);
                detached.push(effect);
            }
            Err(error) => {
                effect["error"] = json!(patch_error(&error));
                failed.push(effect);
            }
        }
    }
    if failed.is_empty() {
        let remaining = lifecycle::read_records(app).await?;
        for ref_ in session_references(
            remaining.as_array().ok_or("invalid session records")?,
            kind,
            id,
        ) {
            failed.push(ref_);
        }
    }
    if failed.is_empty() {
        for reference in found.iter().filter(|r| {
            matches!(
                r["kind"].as_str(),
                Some("default" | "subagent_default" | "aux")
            )
        }) {
            match clear_setting(app, reference, kind, id).await {
                Ok(true) => detached.push(reference.clone()),
                Ok(false) => {}
                Err(error) => {
                    let mut effect = reference.clone();
                    effect["error"] = json!(patch_error(&error));
                    failed.push(effect);
                }
            }
        }
    }
    if failed.is_empty() {
        let current = lifecycle::read_records(app).await?;
        failed = references(
            app,
            current.as_array().ok_or("invalid session records")?,
            kind,
            id,
        )
        .await?;
    }
    if !failed.is_empty() {
        return Ok((
            409,
            rules::detach_failed_response(&json!(failed), &json!(detached)),
        ));
    }
    // If revocation fails, keep the provider and its routes available for a retry.
    // A delete failure after revocation leaves the shares revoked on a retry.
    super::super::agy_accounts::relay_share_operation(
        app,
        "revokeProvider",
        json!({"appType":kind,"providerId":id}),
    )
    .await?;
    // An official-account lane has no row in providers.json: the catalog
    // synthesises it from the account store, so deleting the lane means
    // deleting the account. Everything before this point — references,
    // force detach, share revocation — is the same as for an API-key route.
    let removed = if let Some(vendor) = official_account_vendor(kind, id) {
        let account = id
            .strip_prefix(&format!("{kind}-official-"))
            .unwrap_or_default()
            .to_owned();
        crate::app::account_routes::delete_account(app, vendor, &account).await?;
        true
    } else {
        let answer = records::call(app, json!({"op":"delete","appType":kind,"id":id})).await;
        if answer["ok"] != true {
            return Err(text(&answer["error"], "message").to_string());
        }
        answer["result"] == true
    };
    Ok((
        200,
        rules::delete_response(removed, plan == rules::DeletePlan::Detach, &json!(detached)),
    ))
}

/// The vendor whose account store owns this lane, for official-account lanes
/// only (`<kind>-official-<account id>`). The built-in terminal lane
/// (`<kind>-official`) never reaches delete; routes keep `None`.
fn official_account_vendor(
    kind: &str,
    id: &str,
) -> Option<multicc_core::official_accounts::Vendor> {
    use multicc_core::official_accounts::Vendor;
    let account = id.strip_prefix(&format!("{kind}-official-"))?;
    if !multicc_core::official_accounts::valid_id(account) {
        return None;
    }
    match kind {
        "claude" => Some(Vendor::Claude),
        "codex" => Some(Vendor::Codex),
        _ => None,
    }
}

fn skip(row: &Value, target: Option<&Value>) -> Option<&'static str> {
    if row["taskExecutionSlot"] == true || matches!(row["type"].as_str(), Some("aux" | "gateway")) {
        return Some("system_session");
    }
    if auto_candidates(&desired(row)).is_some() {
        return Some("auto_selection");
    }
    if let Some(target) = target {
        let view = desired(row);
        let facts = rules::provider_cli_facts_from_json(Some(target));
        if !rules::provider_supports_cli(facts.as_ref(), view["cli"].as_str().or(Some("claude"))) {
            return Some("cli_incompatible");
        }
    }
    None
}

fn reassign_row(row: &Value) -> Value {
    let id = text(row, "id");
    json!({"sessionId":id,"label":label(row, &["label","name"], id),"cli":row["cli"].as_str().unwrap_or("claude")})
}

pub(super) async fn reassign(
    app: &Arc<App>,
    kind: &str,
    id: &str,
    target: Option<&str>,
    dry_run: bool,
) -> Result<(u16, Value), String> {
    let _provider_writer = app.providers_write.lock().await;
    let _session_writer = app.session_routes_write.lock().await;
    let (scan, kind_owned, id_owned, target_owned) = (
        app.clone(),
        kind.to_string(),
        id.to_string(),
        target.map(str::to_string),
    );
    let (source, target_row, candidates) =
        tokio::task::spawn_blocking(move || -> Result<_, String> {
            let source = records::summary(&scan, &kind_owned, &id_owned)?;
            let (target_row, candidates) = if let Some(target) = &target_owned {
                (records::summary(&scan, "", target)?, Vec::new())
            } else {
                (
                    None,
                    provider_catalog_snapshot::read(&scan.data_root, &scan.home_dir)?.providers,
                )
            };
            Ok((source, target_row, candidates))
        })
        .await
        .map_err(|_| "provider lookup failed")??;
    let Some(source) = source else {
        return Ok((404, json!({"error":"provider not found"})));
    };
    if let Err((status, message)) = rules::reassign_precheck(id, target, dry_run) {
        return Ok((status, json!({"error":message})));
    }
    if target.is_some() && target_row.is_none() {
        return Ok((404, json!({"error":"target provider not found"})));
    }
    let state = lifecycle::read_records(app).await?;
    let sessions = state.as_array().ok_or("invalid session records")?;
    let refs = references(app, sessions, kind, id).await?;
    let bound: Vec<_> = sessions
        .iter()
        .filter(|row| {
            let view = desired(row);
            matches_cli(&view, kind) && view["provider"] == id
        })
        .collect();
    let mut counts = json!({});
    for role in ["auto_candidate", "subagent", "default", "aux"] {
        counts[role] = json!(refs.iter().filter(|r| r["kind"] == role).count());
    }
    let mut answer = json!({"ok":true,"dryRun":dry_run,"source":{
        "id":id,"name":label(&source,&["name"],id),"appType":kind
    },"otherReferences":counts,"total":bound.len(),"truncated":bound.len()>200,
        "switched":0,"skipped":0,"deferred":0,"results":[],"target":null});
    let Some(target_row) = target_row else {
        let mut seen = HashSet::new();
        let mut targets: Vec<_> = candidates.iter().filter_map(|p| {
            let candidate = p["id"].as_str().filter(|candidate| *candidate != id && seen.insert(*candidate))?;
            let compatible = bound.iter().filter(|row| skip(row, Some(p)).is_none()).count();
            (compatible > 0).then(|| json!({"id":candidate,"appType":p["appType"],"name":label(p,&["name"],candidate),
                "apiFormat":p["apiFormat"],"compatibleSessions":compatible,"skippedSessions":bound.len()-compatible}))
        }).collect();
        targets.sort_by(|a, b| {
            b["compatibleSessions"]
                .as_u64()
                .cmp(&a["compatibleSessions"].as_u64())
                .then_with(|| text(a, "name").cmp(text(b, "name")))
        });
        let shown: Vec<_> = bound
            .iter()
            .take(200)
            .map(|row| {
                let mut view = reassign_row(row);
                view["model"] = desired(row)["model"].clone();
                view["reason"] = json!(skip(row, None));
                view
            })
            .collect();
        answer["targets"] = json!(targets);
        answer["sessions"] = json!(shown);
        return Ok((200, answer));
    };
    let target_id = text(&target_row, "id");
    answer["target"] = json!({"id":target_id,"name":label(&target_row,&["name"],target_id),"appType":target_row["appType"]});
    let mut results = Vec::new();
    for row in bound.iter().take(200) {
        let mut item = reassign_row(row);
        if let Some(reason) = skip(row, Some(&target_row)) {
            item["status"] = json!("skipped");
            item["reason"] = json!(reason);
        } else {
            let view = desired(row);
            let old_model = view["model"].clone();
            let mut patch = json!({"provider":target_id});
            let cli =
                multicc_core::cli_capability::name_of(view["cli"].as_str().unwrap_or("claude"));
            if !provider_routing::valid_model(
                &cli,
                old_model.as_str().unwrap_or_default(),
                &target_row,
            ) {
                patch["model"] = Value::Null;
            }
            match super::super::session_routes::patch_provider_session(
                app,
                text(row, "id"),
                row,
                &patch,
                dry_run,
                false,
            )
            .await
            {
                Ok(applied) => {
                    item["status"] = json!("switched");
                    item["deferred"] = json!(applied["deferred"] == true);
                    item["modelBefore"] = old_model;
                    item["modelAfter"] = applied["model"].clone();
                    item["modelReset"] = json!(item["modelBefore"] != item["modelAfter"]);
                }
                Err(error) => {
                    item["status"] = json!("skipped");
                    item["reason"] = json!("patch_rejected");
                    item["detail"] = json!(patch_error(&error));
                    item["modelBefore"] = old_model;
                }
            }
        }
        results.push(item);
    }
    let switched = results.iter().filter(|r| r["status"] == "switched").count();
    answer["switched"] = json!(switched);
    answer["skipped"] = json!(results.len() - switched);
    answer["deferred"] = json!(results.iter().filter(|row| row["deferred"] == true).count());
    answer["results"] = json!(results);
    Ok((200, answer))
}
