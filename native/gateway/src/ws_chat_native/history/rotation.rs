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
            && handoff.get("reason") == Some(&V::from("manual_native_context_rotate"))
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
        if !store::is_claude(&record) && !store::is_codex(&record) {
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
