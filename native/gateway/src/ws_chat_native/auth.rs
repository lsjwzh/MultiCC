use std::net::IpAddr;
use std::path::Path;

use axum::{body::Body, http::Request};
use multicc_core::auth_runtime::{self, Request as AuthRequest, Response as AuthResponse};
use multicc_core::auth_security;
use multicc_core::http_gate::{self, NodeHeaders};
use multicc_core::js::JsString;
use multicc_core::ws_admission::{self, Facts, ShareAccess};
use multicc_core::{network_policy::env_enabled, session_share};

use super::{shell, store};
use crate::app::App;
use crate::ws_chat::PATH;

pub struct ConnectionRequest {
    pub path: String,
    pub session: Option<String>,
    pub shell: Option<String>,
    pub archive: bool,
    peer: IpAddr,
    headers: NodeHeaders,
    query: Vec<(String, String)>,
}

impl ConnectionRequest {
    pub fn new(request: &Request<Body>, peer: IpAddr) -> Self {
        let query: Vec<_> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or("").as_bytes())
                .into_owned()
                .collect();
        let get = |field| param(&query, field).map(ToOwned::to_owned);
        Self {
            path: request.uri().path().to_owned(),
            session: get("session"),
            shell: get("shell").filter(|value| !value.is_empty()),
            archive: get("historyScope").as_deref() == Some("archive"),
            peer,
            headers: NodeHeaders::from_raw(
                request
                    .headers()
                    .iter()
                    .map(|(key, value)| (key.as_str(), value.as_bytes())),
            ),
            query,
        }
    }

    pub(super) fn query_param(&self, field: &str) -> Option<&str> {
        param(&self.query, field)
    }

    pub async fn facts(&self, app: &App) -> Facts {
        let peer = self.peer.to_string();
        let get = |field| self.query_param(field);
        let cookies = http_gate::parse_cookies(self.headers.get("cookie"));
        let cookie = cookies
            .get("multicc_auth")
            .filter(|value| !value.is_empty());
        let snapshot = if app.auth.has_local() {
            app.auth.snapshot().await.ok()
        } else {
            None
        };
        let secret = snapshot.as_ref().map_or("", |value| value.secret.as_str());
        let now = auth_runtime::now_ms();
        let mut facts = Facts {
            shutting_down: snapshot.as_ref().is_some_and(|value| value.shutting_down),
            peer_allowed: !app.lan_only || http_gate::is_private_network_address(&peer),
            path: self.path.clone(),
            share_param: get("share").unwrap_or("").into(),
            session_param: self.session.clone(),
            addressed_session_id: (self.path == PATH).then(|| self.session.clone()).flatten(),
            local: http_gate::is_local_request(&peer, &self.headers),
            access_token: !secret.is_empty(),
            has_ticket_param: get("ticket").is_some(),
            allow_legacy_cookie: flag("MULTICC_ALLOW_LEGACY_WS_COOKIE"),
            allow_legacy_token: flag("MULTICC_ALLOW_LEGACY_WS_TOKEN"),
            auth_cookie: cookie.is_some(),
            cookie_valid: cookie
                .is_some_and(|value| auth_security::verify_cookie(secret, value, now as i64)),
            token_valid: auth_security::verify_access_token(secret, get("token")),
            machines_present: true,
            ip: Some(peer),
            ..Facts::default()
        };
        if ws_admission::needs_share_record(&facts) {
            let root = app.data_root.clone();
            let token = facts.share_param.clone();
            let cookie = cookies.get(&format!("multicc_share_{token}")).cloned();
            facts.share_access = tokio::task::spawn_blocking(move || {
                read_share(&root, &token, cookie.as_deref(), now)
            })
            .await
            .ok()
            .flatten();
        }
        if app.auth.has_local() && ws_admission::needs_ticket(&facts) {
            let request = AuthRequest::ConsumeTicket {
                ticket: get("ticket").unwrap_or("").into(),
                path: self.path.clone(),
            };
            if let Ok(AuthResponse::Redeemed { metadata, .. }) = app.auth.request(request).await {
                facts.consumed_ticket = ws_admission::ticket_from(&metadata);
            }
            if facts
                .consumed_ticket
                .as_ref()
                .is_some_and(|ticket| !ticket.fleet_directory_id.is_empty())
            {
                if let (Some(id), Ok(records)) =
                    (&facts.addressed_session_id, app.session_records())
                {
                    let key = JsString::from(id.as_str());
                    facts.addressed_directory_id = shell::blocking(move || {
                        Ok(records
                            .session(&key)?
                            .and_then(|row| store::optional_text(&row, "dirId")))
                    })
                    .await
                    .ok()
                    .flatten();
                }
            }
            if let Some(id) = facts
                .consumed_ticket
                .as_ref()
                .map(|ticket| &ticket.machine_grant_id)
                .filter(|id| !id.is_empty())
            {
                let root = app.data_root.to_string_lossy().into_owned();
                let id = id.clone();
                facts.machine_active = tokio::task::spawn_blocking(move || {
                    multicc_core::machines::grant_active(&root, &id)
                })
                .await
                .unwrap_or(false);
            }
        }
        facts
    }
}

fn param<'a>(query: &'a [(String, String)], key: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| env_enabled(&value))
}

fn read_share(root: &Path, token: &str, cookie: Option<&str>, now: f64) -> Option<ShareAccess> {
    let record = session_share::read(root, token, now).ok()??;
    if record["type"] == "messages" {
        return None;
    }
    Some(ShareAccess {
        session_id: Some(record["sessionId"].as_str()?.to_owned()),
        access: session_share::access(&record, token, cookie)?,
    })
}
