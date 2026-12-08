use crate::app::App;
use crate::ws_chat_native::{lifecycle, property, shell, store, value, Session};
use multicc_core::{
    js::{self, JsString, JsValue as V},
    quota_guard,
};
use serde_json::json;
use std::{path::Path, process::Command};

pub(in crate::ws_chat_native) fn pending_rotation(record: &V) -> Option<&V> {
    record.get("pendingCliHandoff").filter(|handoff| {
        handoff.get("status") == Some(&V::from("pending"))
            && matches!(
                handoff.get("reason"),
                Some(V::String(reason))
                    if matches!(
                        reason.as_str_lossy().as_ref(),
                        "manual_native_context_rotate" | "auto_native_context_rotate"
                    )
            )
    })
}

pub(in crate::ws_chat_native) fn pending_checkpoint(record: &V) -> Option<&V> {
    let cli = store::cli(record);
    record.get("pendingCliHandoff").filter(|handoff| {
        handoff.get("status") == Some(&V::from("pending"))
            && handoff.get("toCli") == Some(&V::from(cli.as_str()))
            && store::optional_text(handoff, "id").is_some()
            && matches!(handoff.get("checkpoint"), Some(V::Object(_)))
    })
}

fn rotation_event(plan: &V) -> Option<V> {
    let V::Array(effects) = plan.get("effects")? else {
        return None;
    };
    effects
        .iter()
        .find_map(|effect| effect.get("event").cloned())
}

fn git_snapshot(cwd: &Path, record: &V) -> V {
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("--no-optional-locks")
            .current_dir(cwd)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let branch = git(&["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map(|text| text.trim().to_owned())
        .or_else(|| store::optional_text(record, "branch"));
    let head = git(&["rev-parse", "--verify", "HEAD"]).map(|text| text.trim().to_owned());
    let status = git(&["status", "--porcelain=v1"]);
    let changes: Vec<_> = status
        .as_deref()
        .into_iter()
        .flat_map(str::lines)
        .take(100)
        .collect();
    value(json!({"branch":branch,"head":head,"changes":changes}))
}

pub(super) async fn rotate(app: &App, id: &str) -> Result<(), String> {
    use multicc_core::{chat_context_rotation, cli_switch, random_id};

    let host = &app.native_chat;
    let _lifecycle = host.lock_lifecycle(id).await;
    let session = host.loaded(id).await.ok_or("chat session not found")?;
    let mut state = session.lock().await;
    lifecycle::refresh_chat(app, id, &mut state).await?;
    let _records = host.records.lock().await;
    let owner = app.session_records()?;
    let record = state.stored.record.clone();
    let path = state.stored.history_path.clone();
    let cwd = state.stored.cwd.clone();
    let root = app.data_root.clone();
    let session_id = id.to_owned();
    let busy = state.active.is_some() || state.shell_worker;
    if !busy {
        super::super::turn_runtime::assert_idle(app, id, &state.stored.record).await?;
    }
    let (event, updated) = shell::blocking(move || {
        let cli = store::cli(&record);
        let phase = record.get("taskState").and_then(|task| store::optional_text(task, "runState"));
        let queue = multicc_core::orchestration_store::chat_queue_snapshot(
            &root.join("orchestration.sqlite"), &session_id,
        )?;
        let work_pending = match queue.get("queued") {
            Some(V::Number(n)) => *n > 0.0,
            Some(V::Array(rows)) => !rows.is_empty(),
            _ => false,
        };
        let mut facts = value(json!({
            "exists":true, "kind":store::text(&record,"kind"), "rotationReady":!busy && !work_pending,
            "runState":phase, "cli":cli,
        }));
        quota_guard::set(&mut facts, "pending", property(&record,"pendingCliHandoff"));
        let decision = chat_context_rotation::decision(&facts);
        if let Some(event) = rotation_event(&decision) {
            return Ok((event, None));
        }
        if !store::is_supported_chat_cli(&record) {
            return Ok((value(json!({
                "type":"native_context_rotation_rejected","code":"unsupported_cli"
            })), None));
        }
        let mut checkpoint = cli_switch::checkpoint_from_transcript(
            &path, Some(&record), None,
            cli_switch::DEFAULT_CHECKPOINT_MAX_MESSAGES, cli_switch::DEFAULT_CHECKPOINT_MAX_CHARS,
        )?;
        let now_iso = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for (key, v) in [
            ("version", V::Number(1.0)), ("createdAt", V::from(now_iso)),
            ("fromCli", V::from(cli.as_str())), ("toCli", V::from(cli.as_str())),
            ("git", git_snapshot(&cwd, &record)),
        ] {
            quota_guard::set(&mut checkpoint, key, v);
        }
        let random = random_id::random_uuid_v4().map_err(|error| error.to_string())?.replace('-', "");
        quota_guard::set(&mut facts, "randomHex", V::from(&random[..16]));
        quota_guard::set(&mut facts, "checkpoint", checkpoint);
        let plan = chat_context_rotation::commit(&facts);
        let handoff = plan.get("handoff").cloned().ok_or("rotation has no checkpoint")?;
        let mut event = rotation_event(&plan).ok_or("rotation has no event")?;
        let native = if store::is_claude(&record) {
            random_id::random_uuid_v4().map_err(|error| error.to_string())?
        } else {
            String::new()
        };
        let clear = cli_switch::clear_plan(&js::to_serde(&record))?;
        let count = clear["cleared"].as_u64().unwrap_or(0);
        let updated = lifecycle::transact_session(&owner, "websocket.rotate-native-context", &session_id, |tables| {
            let saved = tables.sessions.get_mut(&JsString::from(session_id.as_str()))
                .filter(|saved| **saved == record)
                .ok_or("chat session changed before context rotation")?;
            let mut remembered = property(saved, "cliStates");
            if let Some(states) = clear["states"].as_array() {
                for entry in states {
                    let Some(key) = entry["cli"].as_str() else { continue };
                    let mut state = property(&remembered, key);
                    quota_guard::set(&mut state, "cliSessionId", V::Null);
                    quota_guard::set(&mut state, "streamSessionId", V::Null);
                    quota_guard::set(&mut remembered, key, state);
                }
            }
            quota_guard::set(saved, "cliStates", remembered);
            quota_guard::set(saved, "_streamSessionId", V::Null);
            quota_guard::set(saved, "cliSessionId", if native.is_empty() { V::Null } else { V::from(native.as_str()) });
            quota_guard::set(saved, "pendingCliHandoff", handoff);
            quota_guard::set(saved, "nativePromptLedger", V::Null);
            Ok(saved.clone())
        })?;
        quota_guard::set(&mut event, "clearedNativeSessions", V::Number(count as f64));
        Ok((event, Some((updated, native))))
    }).await?;
    if let Some((record, native)) = updated {
        state.stored.record = record;
        state.stored.native_id = native;
        state.native_started = false;
        host.hub.clear_replay(id);
    }
    host.publish(id, event, false);
    Ok(())
}

pub(in crate::ws_chat_native) async fn consume_rotation(
    app: &App,
    id: &str,
    state: &mut Session,
) -> Result<(), String> {
    let Some(handoff) = pending_checkpoint(&state.stored.record).cloned() else {
        return Ok(());
    };
    if !state
        .stored
        .messages
        .iter()
        .rev()
        .any(|row| row.get("contextCheckpointId") == handoff.get("id"))
    {
        return Ok(());
    }
    let consumed = multicc_core::cli_switch_runtime::plan(
        "consume",
        &json!({
            "handoff":js::to_serde(&handoff),
            "nowIso":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        }),
    )?;
    let owner = app.session_records()?;
    let _records = app.native_chat.records.lock().await;
    let session = id.to_owned();
    let last = js::from_serde(&consumed["last"]);
    state.stored.record = shell::blocking(move || {
        lifecycle::transact_session(
            &owner,
            "chat.consume-context-rotation",
            &session,
            |tables| {
                let record = tables
                    .sessions
                    .get_mut(&JsString::from(session.as_str()))
                    .ok_or("chat session no longer exists")?;
                if pending_checkpoint(record) == Some(&handoff) {
                    quota_guard::set(record, "lastCliHandoff", last);
                    quota_guard::set(record, "pendingCliHandoff", V::Null);
                }
                Ok(record.clone())
            },
        )
    })
    .await?;
    app.native_chat
        .publish(id, js::from_serde(&consumed["event"]), false);
    Ok(())
}

fn fallback_last_activity_ms(record: &V, messages: &[V]) -> Option<i64> {
    if let Some(V::Number(ts)) = record
        .get("taskState")
        .and_then(|ts| ts.get("lastTurnEndedAt").or_else(|| ts.get("endedAt")))
    {
        if ts.is_finite() && *ts > 0.0 {
            return Some(*ts as i64);
        }
    }
    messages.iter().rev().find_map(|row| {
        if store::text(row, "role") != "assistant" {
            return None;
        }
        match row.get("ts") {
            Some(V::Number(ts)) if ts.is_finite() && *ts > 0.0 => Some(*ts as i64),
            _ => None,
        }
    })
}

/// Strategy A: Cache-aligned idle opportunistic automatic session rollover.
///
/// Evaluated at the turn boundary (`prepare_turn`) right before constructing
/// the next turn's runner. Only triggers when the active native thread has been
/// idle past the CLI's cache TTL AND its last single-request context watermark
/// exceeds the minimum threshold. Unlike manual rotation, only rotates the
/// currently active CLI's native thread and preserves other CLIs' `cliStates`.
pub(in crate::ws_chat_native) async fn auto_rotate_idle_if_needed(
    app: &App,
    id: &str,
    state: &mut Session,
    is_question_answer: bool,
) -> Result<bool, String> {
    use multicc_core::{
        auth_runtime,
        auto_context_rollover::{
            evaluate_idle_rollover, IdleRolloverConfig, IdleRolloverDecision, IdleRolloverInput,
        },
        cli_switch, random_id, transcript_prune,
    };

    let config = IdleRolloverConfig::from_env();
    let record = state.stored.record.clone();
    let cli = store::cli(&record);
    let native_id = state.stored.native_id.clone();
    let is_chat = {
        let kind = store::text(&record, "kind");
        kind.is_empty() || kind == "chat"
    };
    let is_system_session = super::super::prompt_assembly::is_system_session(&record);
    let enabled_by_session = match record.get("autoContextRollover") {
        Some(V::Bool(flag)) => Some(*flag),
        _ => None,
    };
    let session_idle_override_minutes = match record.get("idleRolloverMinutes") {
        Some(V::Number(n)) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
        _ => None,
    };
    let session_min_tokens_override = match record.get("idleRolloverMinContextTokens") {
        Some(V::Number(n)) if n.is_finite() && *n >= 0.0 => Some(*n as u64),
        _ => None,
    };
    let last_context_usage = super::super::prompt_assembly::load_last_context_usage(&record);
    let now_ms = auth_runtime::now_ms() as i64;
    let fallback_last_activity_ms = if last_context_usage.is_none() {
        fallback_last_activity_ms(&record, &state.stored.messages)
    } else {
        None
    };

    // Only measure Claude transcript bytes on disk if `lastContextUsage` is
    // absent AND the cheap idle check already indicates expiry.
    let fallback_estimated_tokens = if last_context_usage.is_none()
        && store::is_claude(&record)
        && state.native_started
        && !native_id.is_empty()
        && fallback_last_activity_ms.is_some_and(|at| {
            let threshold = session_idle_override_minutes
                .map(|m| m.saturating_mul(60 * 1000))
                .unwrap_or_else(|| config.idle_threshold_ms_for_cli(&cli));
            now_ms > at && ((now_ms - at) as u64) >= threshold
        }) {
        let probe_id = native_id.clone();
        let probe_cwd = state.stored.cwd.to_string_lossy().into_owned();
        let probe_home = app.home_dir.to_string_lossy().into_owned();
        shell::blocking(move || {
            let file = transcript_prune::find_transcript_file(
                &probe_cwd,
                Some(&probe_id),
                &probe_home,
            );
            let level = transcript_prune::measure_file(file.as_deref(), &Default::default());
            if !level.found {
                return Ok(None);
            }
            Ok(level
                .estimated_tokens
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|v| v as u64))
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let input = IdleRolloverInput {
        enabled_by_session,
        session_idle_override_minutes,
        session_min_tokens_override,
        is_chat,
        is_system_session,
        is_supported_cli: store::is_supported_chat_cli(&record),
        is_question_answer,
        has_pending_handoff: js::truthy_opt(record.get("pendingCliHandoff")),
        native_started: state.native_started,
        cli: cli.clone(),
        native_id: native_id.clone(),
        now_ms,
        last_context_usage,
        fallback_last_activity_ms,
        fallback_estimated_tokens,
    };

    let IdleRolloverDecision::Rotate {
        trigger,
        idle_ms,
        threshold_ms,
        context_tokens,
        min_context_tokens,
    } = evaluate_idle_rollover(&input, &config)
    else {
        return Ok(false);
    };

    let owner = app.session_records()?;
    let _records = app.native_chat.records.lock().await;
    let path = state.stored.history_path.clone();
    let cwd = state.stored.cwd.clone();
    let session_id = id.to_owned();
    let record_for_tx = record.clone();
    let cli_for_tx = cli.clone();
    let old_native_id = native_id.clone();

    let (updated, new_native, event) = shell::blocking(move || {
        let mut checkpoint = cli_switch::checkpoint_from_transcript(
            &path,
            Some(&record_for_tx),
            None,
            cli_switch::DEFAULT_CHECKPOINT_MAX_MESSAGES,
            cli_switch::DEFAULT_CHECKPOINT_MAX_CHARS,
        )?;
        let now_iso = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        for (key, v) in [
            ("version", V::Number(1.0)),
            ("createdAt", V::from(now_iso.as_str())),
            ("fromCli", V::from(cli_for_tx.as_str())),
            ("toCli", V::from(cli_for_tx.as_str())),
            ("reason", V::from("auto_native_context_rotate")),
            ("trigger", V::from(trigger)),
            ("idleMs", V::Number(idle_ms as f64)),
            ("thresholdMs", V::Number(threshold_ms as f64)),
            ("priorContextTokens", V::Number(context_tokens as f64)),
            ("minContextTokens", V::Number(min_context_tokens as f64)),
            ("git", git_snapshot(&cwd, &record_for_tx)),
        ] {
            quota_guard::set(&mut checkpoint, key, v);
        }
        let random = random_id::random_uuid_v4()
            .map_err(|error| error.to_string())?
            .replace('-', "");
        let checkpoint_id = format!("checkpoint_{}", &random[..16]);
        let mut handoff = value(json!({
            "id": checkpoint_id,
            "fromCli": cli_for_tx,
            "toCli": cli_for_tx,
            "createdAt": now_iso,
            "status": "pending",
            "reason": "auto_native_context_rotate",
            "trigger": trigger,
            "reusedTarget": false,
            "previousNativeSessionId": old_native_id,
        }));
        quota_guard::set(&mut handoff, "checkpoint", checkpoint);

        let new_native = if store::is_claude(&record_for_tx) {
            random_id::random_uuid_v4().map_err(|error| error.to_string())?
        } else {
            String::new()
        };

        let updated = lifecycle::transact_session(
            &owner,
            "chat.auto-idle-context-rotate",
            &session_id,
            |tables| {
                let saved = tables
                    .sessions
                    .get_mut(&JsString::from(session_id.as_str()))
                    .filter(|saved| **saved == record_for_tx)
                    .ok_or("chat session changed before auto idle context rotation")?;

                // Only clear the active CLI's saved session state; preserve all
                // other CLIs' `cliStates` resume IDs!
                if let Some(V::Object(_)) = saved.get("cliStates") {
                    let mut remembered = property(saved, "cliStates");
                    if let Some(V::Object(_)) = remembered.get(cli_for_tx.as_str()) {
                        let mut active_state = property(&remembered, &cli_for_tx);
                        quota_guard::set(&mut active_state, "cliSessionId", V::Null);
                        quota_guard::set(&mut active_state, "streamSessionId", V::Null);
                        quota_guard::set(&mut remembered, &cli_for_tx, active_state);
                        quota_guard::set(saved, "cliStates", remembered);
                    }
                }
                quota_guard::set(saved, "_streamSessionId", V::Null);
                quota_guard::set(
                    saved,
                    "cliSessionId",
                    if new_native.is_empty() {
                        V::Null
                    } else {
                        V::from(new_native.as_str())
                    },
                );
                quota_guard::set(saved, "pendingCliHandoff", handoff);
                quota_guard::set(saved, "nativePromptLedger", V::Null);
                Ok(saved.clone())
            },
        )?;

        let event = value(json!({
            "type": "native_context_rotated",
            "checkpointId": checkpoint_id,
            "clearedNativeSessions": 1,
            "historyPreserved": true,
            "reused": false,
            "automatic": true,
            "reason": "auto_native_context_rotate",
            "trigger": trigger,
            "idleMs": idle_ms,
            "priorContextTokens": context_tokens,
        }));
        Ok((updated, new_native, event))
    })
    .await?;

    state.stored.record = updated;
    state.stored.native_id = new_native;
    state.native_started = false;
    app.native_chat.hub.clear_replay(id);
    app.native_chat.publish(id, event, false);
    Ok(true)
}
