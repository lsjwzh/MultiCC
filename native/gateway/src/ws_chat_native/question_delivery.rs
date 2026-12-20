//! Provider signals and Router questions enter the chat owner's durable state.
use super::{question, shell, store};
use crate::app::App;
use multicc_core::{js::JsValue as V, quota_guard, session_question};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

pub(crate) async fn cwd(app: &App, id: &str) -> Result<PathBuf, String> {
    let session = app.native_chat.session(app, id).await?;
    let record = session.lock().await.stored.record.clone();
    let (root, home, package, id) = (
        app.data_root.clone(),
        app.home_dir.clone(),
        app.package_root.clone(),
        id.to_owned(),
    );
    shell::blocking(move || store::resolve_cwd(&record, &root, &home, &package, &id)).await
}

pub(crate) async fn queue_changed(app: &App, id: &str) {
    let file = app.data_root.join("orchestration.sqlite");
    let session = id.to_owned();
    if let Ok(frame) = shell::blocking(move || {
        multicc_core::orchestration_store::chat_queue_snapshot(&file, &session)
    })
    .await
    {
        if let Some(loaded) = app.native_chat.loaded(id).await {
            loaded.lock().await.last_queue_snapshot =
                Some(multicc_core::js::json_stringify_or_undefined(&frame));
        }
        app.native_chat.publish(id, frame, false);
    }
}

pub(super) async fn queue_changed_if_modified(
    app: &App,
    id: &str,
    session: &tokio::sync::Mutex<super::Session>,
) {
    let file = app.data_root.join("orchestration.sqlite");
    let session_id = id.to_owned();
    if let Ok(frame) = shell::blocking(move || {
        multicc_core::orchestration_store::chat_queue_snapshot(&file, &session_id)
    })
    .await
    {
        let encoded = multicc_core::js::json_stringify_or_undefined(&frame);
        let changed = {
            let mut state = session.lock().await;
            if state.last_queue_snapshot.as_deref() == Some(encoded.as_str()) {
                false
            } else {
                state.last_queue_snapshot = Some(encoded);
                true
            }
        };
        if changed {
            app.native_chat.publish(id, frame, false);
        }
    }
}

pub(crate) async fn provider_signal(
    app: &App,
    id: &str,
    turn: &str,
    mut signal: V,
) -> Result<Value, Value> {
    let native_request = signal
        .get("nativeRequestId")
        .filter(|value| **value != V::Null)
        .map(multicc_core::js::json_stringify_or_undefined);
    quota_guard::set(&mut signal, "sessionId", V::from(id));
    quota_guard::set(&mut signal, "turnId", V::from(turn));
    let mut signal = session_question::adapter_signal(&signal);
    if signal == V::Null {
        return Err(json!({"code":"invalid_arguments","message":"question is required"}));
    }
    if let Some(identity) = native_request {
        let digest = format!("{:x}", Sha256::digest(identity.as_bytes()));
        quota_guard::set(
            &mut signal,
            "requestId",
            V::from(format!("codex_{turn}_{}", &digest[..16])),
        );
    }
    record(app, id, turn, signal).await
}

pub(crate) async fn record(app: &App, id: &str, turn: &str, signal: V) -> Result<Value, Value> {
    if signal.get("sessionId") != Some(&V::from(id)) || signal.get("turnId") != Some(&V::from(turn))
    {
        return Err(json!({"code":"turn_not_active"}));
    }
    let session = app
        .native_chat
        .session(app, id)
        .await
        .map_err(|_| json!({"code":"turn_not_active"}))?;
    let state = session.lock().await;
    if !state.active.as_ref().is_some_and(|active| {
        active.id == turn
            && active
                .cancel
                .as_ref()
                .is_some_and(|cancel| !cancel.is_closed())
    }) {
        return Err(json!({"code":"turn_not_active"}));
    }
    let request_id = store::text(&signal, "requestId");
    let secret = signal.get("inputType") == Some(&V::from("secret"));
    let scheduler = app.orchestration.clone();
    let session_id = id.to_owned();
    let record = state.stored.record.clone();
    let saved = shell::blocking(move || {
        question::transition(
            &scheduler,
            &session_id,
            &record,
            V::object(vec![("action", V::from("record")), ("signal", signal)]),
        )
    })
    .await
    .map_err(|_| json!({"code":"user_input_record_failed"}))?;
    if saved.result["ok"] != true {
        return Err(saved.result);
    }
    if saved.notification != V::Null {
        app.native_chat.publish(id, saved.notification, false);
    }
    let (status, instruction) = if secret {
        ("waiting_secret_input_recorded",
         "A secure local input dialog is now shown to the user. Tell the user the dialog is open and stop this turn without running more tools. The value is saved directly into the local MultiCC vault. The next user message only confirms the entry name is stored.")
    } else {
        (
            "waiting_reply_signal_recorded",
            "Present the recorded question to the user as the final response and stop this turn.",
        )
    };
    Ok(json!({
        "ok":true,"status":status,"request_id":request_id,
        "duplicate":saved.result["duplicate"],"instruction":instruction,
    }))
}
