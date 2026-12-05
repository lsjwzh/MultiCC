//! Trusted callers from the resident IM owner enter the same chat writer and
//! turn admission as the public WebSocket. Replies match a durable user row.
use super::*;
use multicc_core::chat_history_file;
use std::path::Path;

pub(crate) async fn im_admit(
    app: &Arc<App>,
    id: &str,
    client_id: &str,
    prompt: &str,
) -> Result<(), &'static str> {
    let session = app
        .native_chat
        .session(app, id)
        .await
        .map_err(|_| "channel gateway unavailable")?;
    admit(
        app,
        id,
        &session,
        None,
        prompt,
        &json!({"clientMsgId":client_id}),
    )
    .await
    .map_err(|(code, _)| code)
}

pub(crate) async fn im_wait(app: &App, id: &str, client_id: &str) -> Option<String> {
    let session = app.native_chat.session(app, id).await.ok()?;
    tokio::time::timeout(Duration::from_secs(600), async {
        loop {
            let state = session.lock().await;
            if let Some(turn) = state
                .stored
                .messages
                .iter()
                .rev()
                .find(|row| {
                    is_role(row, "user")
                        && optional_text(row, "clientMsgId").as_deref() == Some(client_id)
                })
                .and_then(|row| optional_text(row, "turnId"))
            {
                if state.active.as_ref().is_none_or(|active| active.id != turn) {
                    return state
                        .stored
                        .messages
                        .iter()
                        .rev()
                        .find(|row| {
                            is_role(row, "assistant")
                                && !js::truthy_opt(row.get("partial"))
                                && !js::truthy_opt(row.get("error"))
                                && optional_text(row, "turnId").as_deref() == Some(turn.as_str())
                        })
                        .and_then(|row| optional_text(row, "content"));
                }
            }
            drop(state);
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    })
    .await
    .ok()
    .flatten()
}

pub(crate) async fn im_record(
    app: &Arc<App>,
    id: &str,
    cli: Option<&str>,
    label: Option<&str>,
    op: &str,
) -> Result<Value, String> {
    lifecycle::check_id(id)?;
    let records = app.session_records()?;
    let id = id.to_owned();
    let key = JsString::from(id.as_str());
    if op == "get" {
        return shell::blocking(move || {
            Ok(records
                .session(&key)?
                .filter(is_gateway)
                .as_ref()
                .map(js::to_serde)
                .unwrap_or(Value::Null))
        })
        .await;
    }

    let app = app.clone();
    let op = op.to_owned();
    let cli = cli.map(str::to_owned);
    let label = label.map(str::to_owned);
    // Keep the live lock and the committed snapshot together if the HTTP
    // caller leaves while a reset or a deletion is writing.
    tokio::spawn(async move {
        let host = &app.native_chat;
        let _lifecycle = host.lock_lifecycle(&id).await;
        let mut locked = lifecycle::lock_session(host, &id).await;
        if locked.live.as_ref().is_some_and(|state| {
            !lifecycle::available(state) || state.active.is_some() || state.shell_worker
        }) {
            return Err("gateway has an active turn".into());
        }
        let owner = records.clone();
        let lookup = key.clone();
        let previous = shell::blocking(move || owner.session(&lookup)).await?;
        if let Some(record) = &previous {
            if !is_gateway(record) {
                return Err("gateway session ID is occupied".into());
            }
            turn_runtime::assert_idle(&app, &id, record).await?;
        }

        let root = app.data_root.clone();
        let home = app.home_dir.clone();
        let session = id.clone();
        let cached = locked.live.is_some();
        let delete = op == "delete";
        let (record, changed, clear) = shell::blocking(move || {
            lifecycle::transact_session(&records, "im.gateway-session", &session, |tables| {
                let existing = tables.sessions.get(&key).cloned();
                if existing.as_ref().is_some_and(|row| !is_gateway(row)) {
                    return Err("gateway session ID is occupied".into());
                }
                match (op.as_str(), &existing) {
                    ("reset" | "delete", None) => return Ok((V::Null, false, false)),
                    ("set", Some(row))
                        if cli.as_deref() == optional_text(row, "cli").as_deref() =>
                    {
                        return Ok((row.clone(), false, false));
                    }
                    ("reset" | "delete" | "set", _) => {}
                    _ => return Err("invalid gateway operation".into()),
                }
                if delete {
                    tables.sessions.remove(&key);
                    return Ok((V::Null, true, false));
                }
                let clear = op == "reset" || existing.is_none();
                let mut record = if let Some(mut row) = existing {
                    if let Some(cli) = cli {
                        quota_guard::set(&mut row, "cli", V::from(cli));
                    }
                    for field in ["cliSessionId", "_streamSessionId"] {
                        quota_guard::set(&mut row, field, V::Null);
                    }
                    row
                } else {
                    let directory = if session == "__gateway__" {
                        "gateway"
                    } else {
                        session.trim_matches('_')
                    };
                    let cwd = home.join(".multicc").join(directory);
                    std::fs::create_dir_all(&cwd).map_err(|error| error.to_string())?;
                    value(
                        json!({"id":session,"type":"gateway","kind":"chat","cli":cli,
                        "cliSessionId":null,"label":label,"cwd":cwd,"createdAt":chrono::Utc::now()
                            .to_rfc3339_opts(chrono::SecondsFormat::Millis,true)}),
                    )
                };
                if cached && store::is_claude(&record) {
                    let native_id =
                        random_id::random_uuid_v4().map_err(|error| error.to_string())?;
                    quota_guard::set(&mut record, "cliSessionId", V::from(native_id));
                }
                if clear {
                    clear_history(&root, &session)?;
                }
                tables.sessions.insert(record.clone())?;
                Ok((record, true, clear))
            })
        })
        .await?;

        if changed {
            host.hub.clear_replay(&id);
            if delete {
                lifecycle::retire_deleted_session(host, &id, locked.live.as_deref_mut()).await;
            } else if let Some(state) = locked.live.as_deref_mut() {
                lifecycle::refresh_live(state, record.clone(), None).await;
                if clear {
                    state.stored.messages.clear();
                    state.stored.hidden.clear();
                }
                state.native_started = false;
            }
        }
        Ok(js::to_serde(&record))
    })
    .await
    .map_err(|error| error.to_string())?
}

fn is_gateway(row: &V) -> bool {
    store::public_chat(row) && store::text(row, "type") == "gateway"
}

fn clear_history(root: &Path, id: &str) -> Result<(), String> {
    let history = root.join("chat_history");
    let transcript = chat_history_file::transcript_path(&history, id);
    if transcript.exists() {
        store::write_history(&transcript, &mut Vec::new()).map_err(|err| err.error.to_string())?;
    }
    let visibility = chat_history_file::visibility_path(&history, id);
    if let Err(err) = std::fs::remove_file(visibility) {
        if err.kind() != std::io::ErrorKind::NotFound {
            return Err(err.to_string());
        }
    }
    Ok(())
}
