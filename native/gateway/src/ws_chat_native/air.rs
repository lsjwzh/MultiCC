use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use multicc_core::{
    js::number::js_string_to_number,
    workspace_sockets::{Heartbeat, HeartbeatTick},
};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::{tungstenite::Message, WebSocketStream};

use super::{close_socket, send_message, ConnectionRequest, SEND_TIMEOUT};
use crate::{
    app::{air_routes::native, App},
    ws_chat,
};

pub(super) async fn serve<S>(
    app: &Arc<App>,
    request: &ConnectionRequest,
    socket: &mut WebSocketStream<S>,
) where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let day = js_string_to_number(request.query_param("dayStart").unwrap_or_default());
    let day = if day.is_finite() { day } else { 0.0 };
    let mut cursor = request.query_param("cursor").unwrap_or_default().to_owned();
    let Ok(mut publication) = native::subscribe(app).await else {
        close_socket(socket, Some(1013), "首页摘要正在准备").await;
        return;
    };
    let mut ping = ws_chat::heartbeat_interval();
    let mut heartbeat = Heartbeat::default();
    let mut previous_status = None;
    loop {
        let Ok(sync) = native::socket_sync(app, cursor, day).await else {
            close_socket(socket, Some(1013), "首页摘要正在准备").await;
            return;
        };
        let Some(next_cursor) = sync["cursor"].as_str() else {
            close_socket(socket, Some(1013), "首页摘要正在准备").await;
            return;
        };
        if !send_update(socket, &sync, previous_status.as_ref()).await {
            return;
        }
        cursor = next_cursor.to_owned();
        previous_status = Some(sync["issue"].clone());

        // Keep the subscribed generation pending until after replay. If a
        // publication races with the replay, the next pass uses its new cursor.
        loop {
            tokio::select! {
                changed = publication.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    break;
                }
                _ = ping.tick() => {
                    if heartbeat.tick() != HeartbeatTick::Ping
                        || !send_message(socket, Message::Ping(Default::default())).await
                    {
                        return;
                    }
                }
                message = socket.next() => match message {
                    Some(Ok(Message::Pong(_))) => heartbeat.on_pong(),
                    Some(Ok(Message::Ping(_))) => {
                        let _ = tokio::time::timeout(SEND_TIMEOUT, socket.flush()).await;
                    }
                    Some(Ok(Message::Close(_))) => {
                        let _ = tokio::time::timeout(SEND_TIMEOUT, socket.flush()).await;
                        return;
                    }
                    None | Some(Err(_)) => return,
                    _ => {}
                },
            }
        }
    }
}

async fn send_update<S>(
    socket: &mut WebSocketStream<S>,
    sync: &Value,
    previous_issue: Option<&Value>,
) -> bool
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let reset = sync["reset"] == true;
    if reset {
        let frame = json!({"type":"air_reset", "cursor":sync["cursor"]});
        if !send_message(socket, Message::Text(frame.to_string().into())).await {
            return false;
        }
    } else if let Some(events) = sync["events"].as_array() {
        for mut event in events.iter().cloned() {
            event["taskStats"] = sync["taskStats"].clone();
            if !send_message(socket, Message::Text(event.to_string().into())).await {
                return false;
            }
        }
    }

    let mut status = match previous_issue {
        None if !reset => {
            json!({"type":"air_synced", "cursor":sync["cursor"], "checkedAt":sync["checkedAt"]})
        }
        Some(previous) if previous != &sync["issue"] => json!({"type":"air_status"}),
        _ => return true,
    };
    status["degraded"] = sync["degraded"].clone();
    if let Some(issue) = sync.get("issue") {
        status["issue"] = issue.clone();
    }
    send_message(socket, Message::Text(status.to_string().into())).await
}
