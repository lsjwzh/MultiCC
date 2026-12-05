//! The standalone HTTP and socket admission paths share the durable share records.
use super::{
    express::{self, RequestCtx},
    App,
};
use axum::{body::Body, http::Response};
use multicc_core::{
    auth_runtime, chat_history_file, http_gate,
    js::{
        self,
        serde::{js_string, js_to_number, truthy},
        string::{js_trim, utf16_len},
        JsString, JsValue,
    },
    message_page,
    session_records::SessionRecords,
    session_share,
    share_machine_routes::Route,
};
use serde_json::{json, Value};
use std::{io, path::Path};

pub(super) fn management(route: Route) -> bool {
    matches!(
        route,
        Route::SessionShareCreate
            | Route::SessionMessageShare
            | Route::SessionSharesList
            | Route::SessionShareRevoke
    )
}

pub(super) fn claims(route: Route) -> bool {
    management(route)
        || matches!(
            route,
            Route::ShareAuth | Route::ShareEntry | Route::ShareHistory | Route::ShareSession
        )
}

fn reply(status: u16, body: Value) -> Value {
    json!({"status":status,"body":body})
}

fn failure(status: u16, message: &str) -> Value {
    reply(status, json!({"error":message}))
}

fn internal(record: &JsValue) -> bool {
    record.get("taskExecutionSlot") == Some(&JsValue::Bool(true))
}

pub(super) async fn guard(app: &App, id: &str) -> Result<bool, ()> {
    let records = app.session_records().map_err(|_| ())?;
    let id = JsString::from(id);
    tokio::task::spawn_blocking(move || {
        Ok(records
            .session(&id)
            .map_err(|_| ())?
            .as_ref()
            .is_some_and(internal))
    })
    .await
    .map_err(|_| ())?
}

fn visible_history(root: &Path, session: &str, include_hidden: bool) -> io::Result<Vec<Value>> {
    let directory = root.join("chat_history");
    let path = chat_history_file::transcript_path(&directory, session);
    let rows = chat_history_file::read_transcript(&path)?;
    let hidden = if include_hidden {
        Default::default()
    } else {
        chat_history_file::read_hidden_ids(&chat_history_file::visibility_path(
            &directory, session,
        ))?
    };
    Ok(rows
        .into_iter()
        .enumerate()
        .filter_map(|(index, mut row)| {
            if !matches!(row, JsValue::Object(_)) {
                return None;
            }
            if !js::truthy_opt(row.get("id")) {
                let id = message_page::disk_legacy_id(session, index);
                multicc_core::quota_guard::set(&mut row, "id", JsValue::from(id));
            }
            if matches!(row.get("id"), Some(JsValue::String(id)) if hidden.contains(id)) {
                return None;
            }
            Some(js::to_serde(&row))
        })
        .collect())
}

fn selected_messages(root: &Path, session: &str, input: &Value) -> Result<Vec<Value>, ()> {
    let Some(indices) = input["indices"]
        .as_array()
        .filter(|indices| !indices.is_empty())
    else {
        return Ok(Vec::new());
    };
    let history = visible_history(root, session, true).map_err(|_| ())?;
    Ok(indices
        .iter()
        .filter_map(|index| {
            let key = js_string(index);
            let index = key.parse::<usize>().ok()?;
            if index.to_string() != key {
                return None;
            }
            let row = history.get(index)?;
            let role = if row["role"] == "user" {
                "user"
            } else {
                "assistant"
            };
            let mut selected =
                json!({"role":role, "content":row["content"].as_str().unwrap_or("")});
            if let Some(tools) = row["tools"].as_array() {
                selected["tools"] = tools
                    .iter()
                    .map(|tool| {
                        let mut item = serde_json::Map::new();
                        for key in ["name", "input"] {
                            if let Some(value) = tool.get(key) {
                                item.insert(key.to_owned(), value.clone());
                            }
                        }
                        Value::Object(item)
                    })
                    .collect::<Vec<_>>()
                    .into();
            }
            selected["ts"] = row
                .get("ts")
                .filter(|v| truthy(v))
                .cloned()
                .unwrap_or_default();
            Some(selected)
        })
        .collect())
}

fn public_url(record: &Value, request_base: &str) -> Value {
    let mut result = session_share::public_record(record);
    let base = record["publicBaseUrl"].as_str().unwrap_or(request_base);
    let token = record["token"].as_str().unwrap_or_default();
    result["url"] = json!(format!("{base}/share/{token}"));
    result
}

fn create(
    root: &Path,
    records: &SessionRecords,
    id: &str,
    request_base: &str,
    input: &Value,
    messages: bool,
    now: f64,
) -> Result<Value, ()> {
    let Some(record) = records.session(&JsString::from(id)).map_err(|_| ())? else {
        return Ok(failure(404, "session not found"));
    };
    if internal(&record) {
        return Ok(failure(404, "session not found"));
    }
    let session = js::to_serde(&record);
    if !messages && session["type"] == "aux" {
        return Ok(failure(400, "cannot share system session"));
    }
    let picked = if messages {
        let picked = selected_messages(root, id, input)?;
        if picked.is_empty() {
            return Ok(failure(400, "no valid messages selected"));
        }
        Some(picked)
    } else {
        None
    };
    let base = match input
        .get("publicBaseUrl")
        .filter(|v| !v.is_null() && *v != "")
    {
        None => None,
        Some(raw) => {
            let text = js_string(raw);
            let text = js_trim(&text);
            let parsed = url::Url::parse(text).ok().filter(|url| {
                !text.is_empty()
                    && utf16_len(text) <= 2048
                    && matches!(url.scheme(), "http" | "https")
                    && url.username().is_empty()
                    && url.password().is_none()
            });
            let Some(parsed) = parsed else {
                return Ok(failure(400, "publicBaseUrl must be an http(s) URL"));
            };
            Some(parsed.origin().ascii_serialization())
        }
    };
    let password = input
        .get("password")
        .filter(|v| !v.is_null())
        .map(js_string)
        .unwrap_or_default();
    if password.len() > 4096 {
        return Ok(failure(400, "share password is too long"));
    }
    let operate = !messages && input["access"] == "operate";
    if operate && password.is_empty() {
        return Ok(failure(400, "operate share requires a password"));
    }
    let expires_at = match input.get("expiresAt").filter(|v| !v.is_null() && *v != "") {
        None => None,
        Some(value) => {
            let expiry = js_to_number(value);
            if !expiry.is_finite()
                || expiry.fract() != 0.
                || expiry <= 0.
                || expiry > 9_007_199_254_740_991.
            {
                return Ok(failure(400, "invalid share expiry"));
            }
            Some(expiry as u64)
        }
    };
    let label = input
        .get("label")
        .filter(|v| truthy(v))
        .or_else(|| session.get("label").filter(|v| truthy(v)))
        .cloned()
        .unwrap_or_else(|| json!(id));
    let token = session_share::random(18, true).map_err(|_| ())?;
    let secret = session_share::random(16, false).map_err(|_| ())?;
    let (salt, hash) = if password.is_empty() {
        (None, None)
    } else {
        let salt = session_share::random(16, false).map_err(|_| ())?;
        let hash = session_share::hash(&password, &salt).map_err(|_| ())?;
        (Some(salt), Some(hash))
    };
    let mut record = json!({
        "token":token,"sessionId":id,"access":if operate {"operate"} else {"view"},
        "createdAt":now as u64,"expiresAt":expires_at,"label":label,"publicBaseUrl":base,
        "salt":salt,"pwHash":hash,"secret":secret,
    });
    if let Some(picked) = picked {
        record["type"] = json!("messages");
        record["messages"] = json!(picked);
    }
    let public = public_url(&record, request_base);
    session_share::insert(root, record).map_err(|_| ())?;
    let mut body = json!({"ok":true});
    if let (Some(body), Value::Object(fields)) = (body.as_object_mut(), public) {
        body.extend(fields);
    }
    Ok(reply(200, body))
}

fn page(root: &Path, id: &str, query: &Value) -> Result<Value, ()> {
    let numeric = query["limit"]
        .as_str()
        .and_then(|value| value.parse::<i64>().ok());
    let q = message_page::Query {
        around: query["around"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
        before: query["before"]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_owned),
        limit: numeric
            .filter(|value| *value != 0)
            .unwrap_or(5)
            .clamp(1, 100) as usize,
        ..Default::default()
    };
    let around = q.around.is_some();
    let scope = message_page::Scope {
        session_ids: vec![id.to_owned()],
        ..Default::default()
    };
    let (status, body) = message_page::read(root, scope, json!({}), q).map_err(|_| ())?;
    let message_page::Body::Json(body) = body else {
        return Err(());
    };
    let source: Value = serde_json::from_slice(&body).map_err(|_| ())?;
    let mut result = json!({"messages":source["messages"],"hasMore":source["hasMore"]});
    if around {
        result["found"] = source["found"].clone();
        result["hasNewer"] = source["hasNewer"].clone();
    }
    Ok(reply(status, result))
}

#[allow(clippy::too_many_arguments)]
// entry point threads every route dependency explicitly
fn entry(
    root: &Path,
    records: &SessionRecords,
    route: Route,
    params: &Value,
    cookie: &str,
    request_base: &str,
    body: &Value,
    query: &Value,
) -> Result<Value, ()> {
    let now = auth_runtime::now_ms();
    let id = params["id"].as_str().unwrap_or_default();
    let token = params["token"].as_str().unwrap_or_default();
    match route {
        Route::SessionShareCreate | Route::SessionMessageShare => {
            return create(
                root,
                records,
                id,
                request_base,
                body,
                route == Route::SessionMessageShare,
                now,
            );
        }
        Route::SessionSharesList => {
            let shares = session_share::list(root, id, now).map_err(|_| ())?;
            let shares: Vec<_> = shares
                .iter()
                .map(|row| public_url(row, request_base))
                .collect();
            return Ok(reply(200, json!({"shares":shares})));
        }
        Route::SessionShareRevoke => {
            return Ok(
                match session_share::revoke(root, id, token, now).map_err(|_| ())? {
                    Some(revoked) => reply(200, json!({"ok":revoked})),
                    None => failure(400, "token does not belong to this session"),
                },
            );
        }
        _ => {}
    }
    let Some(record) = session_share::read(root, token, now).map_err(|_| ())? else {
        return Ok(failure(404, "share not found or expired"));
    };
    let access = record["access"].as_str().ok_or(())?;
    let protected = truthy(&record["pwHash"]);
    if record["token"] != token
        || !matches!(access, "view" | "operate")
        || (access == "operate" && !protected)
    {
        return Err(());
    }
    if route == Route::ShareAuth {
        if protected {
            let password = body
                .get("password")
                .filter(|v| !v.is_null())
                .map(js_string)
                .unwrap_or_default();
            let valid = !password.is_empty()
                && password.len() <= 4096
                && session_share::hash(&password, record["salt"].as_str().ok_or(())?).is_ok_and(
                    |hash| session_share::equal(&hash, record["pwHash"].as_str().unwrap_or("")),
                );
            if !valid {
                return Ok(failure(403, "密码错误"));
            }
        }
        let secret = record["secret"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(())?;
        if !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(());
        }
        let value = session_share::cookie(secret, token);
        let header = format!(
            "multicc_share_{token}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age=604800"
        );
        return Ok(
            json!({"status":200,"headers":[["Set-Cookie",header]],"body":{"ok":true,"access":access}}),
        );
    }
    if session_share::access(&record, token, Some(cookie)).is_none() {
        return Ok(reply(401, json!({"needPassword":true})));
    }
    let label = record.get("label").filter(|v| truthy(v));
    if record["type"] == "messages" {
        return Ok(if route == Route::ShareHistory {
            reply(200, json!({"messages":[],"hasMore":false}))
        } else {
            reply(
                200,
                json!({"access":"view","type":"messages",
                "label":label.cloned().unwrap_or_else(||json!("消息分享")),
                "messages":record.get("messages").filter(|v| truthy(v)).cloned().unwrap_or_else(||json!([]))}),
            )
        });
    }
    let id = record["sessionId"].as_str().ok_or(())?;
    let Some(session) = records
        .session(&JsString::from(id))
        .map_err(|_| ())?
        .filter(|session| !internal(session))
    else {
        return Ok(failure(404, "session no longer exists"));
    };
    if route == Route::ShareHistory {
        return page(root, id, query);
    }
    let session = js::to_serde(&session);
    let label = label
        .filter(|_| route == Route::ShareEntry)
        .or_else(|| session.get("label").filter(|v| truthy(v)));
    let mut result = json!({"access":access,"type":"session","sessionId":id,
        "label":label.cloned().unwrap_or_else(||json!(id)),
        "cli":session.get("cli").filter(|v|truthy(v)).cloned().unwrap_or_else(||json!("claude"))});
    if route == Route::ShareSession {
        result["messages"] = json!(visible_history(root, id, false).map_err(|_| ())?);
    }
    Ok(reply(200, result))
}

pub(super) async fn handle(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    params: Value,
    body: Value,
    query: Value,
) -> Response<Body> {
    let cookies = http_gate::parse_cookies(ctx.headers.get("cookie"));
    let token = params["token"].as_str().unwrap_or_default();
    let cookie = cookies
        .get(&format!("multicc_share_{token}"))
        .cloned()
        .unwrap_or_default();
    let proto = ctx
        .headers
        .get("x-forwarded-proto")
        .and_then(|value| value.split(',').next())
        .map(|value| js_trim(value).to_ascii_lowercase())
        .filter(|value| matches!(value.as_str(), "http" | "https"))
        .unwrap_or_else(|| "http".into());
    let host = ctx.headers.get("host").unwrap_or_default();
    let request_base = format!("{proto}://{host}");
    let Ok(records) = app.session_records() else {
        return express::error(ctx, 500, "session records unavailable");
    };
    let root = app.data_root.clone();
    match tokio::task::spawn_blocking(move || {
        entry(
            &root,
            &records,
            route,
            &params,
            &cookie,
            &request_base,
            &body,
            &query,
        )
    })
    .await
    {
        Ok(Ok(reply)) => super::share_machine_routes::relay(ctx, reply),
        _ => {
            let error = match route {
                Route::SessionShareCreate => "share creation failed",
                Route::SessionMessageShare => "message share creation failed",
                Route::SessionSharesList => "share listing failed",
                Route::SessionShareRevoke => "share revoke failed",
                Route::ShareAuth => "share authentication failed",
                Route::ShareHistory => "shared history read failed",
                Route::ShareSession => "shared session read failed",
                _ => "shared entry read failed",
            };
            express::json(ctx, 500, &json!({"error":error}), &[])
        }
    }
}
