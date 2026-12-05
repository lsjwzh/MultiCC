//! Account-bound PKCE transactions. Both callback transports consume the same
//! one-shot authorization reply and only the current flow may persist tokens.
use std::{
    future::IntoFuture,
    net::Ipv4Addr,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    extract::State,
    http::{StatusCode, Uri},
    response::{Html, IntoResponse},
    routing::get,
    Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use multicc_core::official_accounts::{self as accounts, Vendor};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::oneshot, task::JoinHandle};
use url::{form_urlencoded, Host, Url};

use super::App;

const CLAUDE_REDIRECT: &str = "http://localhost:54545/callback";
const CLAUDE_CLIENT: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
const CODEX_CLIENT: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const STATE_MISMATCH: &str = "state mismatch (possible CSRF) — login discarded";

type Submission = Arc<Mutex<Option<oneshot::Sender<Result<String, String>>>>>;

#[derive(Clone)]
struct Callback {
    port: u16,
    path: &'static str,
    state: String,
    submission: Submission,
}

impl Callback {
    fn parse_query(&self, url: &Url) -> Result<String, &'static str> {
        let query = |key: &str| {
            url.query_pairs()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.into_owned())
        };
        let state = query("state").ok_or("that callback address has no state to verify")?;
        if state != self.state {
            return Err(STATE_MISMATCH);
        }
        if query("error").is_some() {
            return Err("authorization was denied");
        }
        let code = query("code")
            .filter(|value| !value.is_empty())
            .ok_or("that callback address has no code")?;
        self.check_code(&code)
    }

    fn check_code(&self, code: &str) -> Result<String, &'static str> {
        if let Some((code, state)) = code.split_once('#') {
            if state != self.state {
                return Err(STATE_MISMATCH);
            }
            if !code.is_empty() {
                return Ok(code.to_owned());
            }
        } else if !code.is_empty() {
            return Ok(code.to_owned());
        }
        Err("that callback address has no code")
    }

    fn parse_paste(&self, raw: &str) -> Result<String, &'static str> {
        let raw = raw.trim();
        let lower = raw.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            let url = Url::parse(raw).map_err(|_| "that address is not a valid URL")?;
            if !matches!(url.host(), Some(Host::Domain("localhost")))
                && !matches!(url.host(), Some(Host::Ipv4(ip)) if ip == Ipv4Addr::LOCALHOST)
                && !matches!(url.host(), Some(Host::Ipv6(ip)) if ip.is_loopback())
            {
                return Err("that address is not a loopback callback for this sign-in");
            }
            if url.port_or_known_default() != Some(self.port) {
                return Err("that address is from a different sign-in (port mismatch)");
            }
            if url.path() != self.path {
                return Err("that address is not a sign-in callback");
            }
            return self.parse_query(&url);
        }
        if raw.chars().any(char::is_whitespace) || !raw.contains('#') {
            return Err("paste the whole callback address, or the code shown as code#state");
        }
        self.check_code(raw)
    }

    fn submit(&self, result: Result<String, String>) -> bool {
        self.submission
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
            .is_some_and(|sender| sender.send(result).is_ok())
    }
}

async fn browser_callback(State(callback): State<Callback>, uri: Uri) -> impl IntoResponse {
    let Ok(url) = Url::parse(&format!("http://127.0.0.1{uri}")) else {
        return (StatusCode::BAD_REQUEST, Html("Invalid callback URL"));
    };
    match callback.parse_query(&url) {
        Ok(code) if callback.submit(Ok(code.clone())) => (
            StatusCode::OK,
            Html("登录已提交，可以关闭本页并回到 MultiCC 查看账号。"),
        ),
        Ok(_) => (StatusCode::CONFLICT, Html("登录请求已处理。")),
        Err("authorization was denied") => {
            callback.submit(Err("authorization was denied".into()));
            (StatusCode::OK, Html("授权未完成，请回到 MultiCC 重试。"))
        }
        Err(_) => (
            StatusCode::BAD_REQUEST,
            Html("回调验证失败，请检查登录页面。"),
        ),
    }
}

struct Pending {
    id: String,
    url: String,
    callback: Callback,
    task: JoinHandle<()>,
}

#[derive(Default)]
struct VendorFlows {
    pending: Option<Pending>,
    states: std::collections::HashMap<String, Value>,
}

#[derive(Default)]
pub(crate) struct LoginFlows {
    claude: Mutex<VendorFlows>,
    codex: Mutex<VendorFlows>,
}

impl LoginFlows {
    fn lock(&self, vendor: Vendor) -> std::sync::MutexGuard<'_, VendorFlows> {
        match vendor {
            Vendor::Claude => &self.claude,
            Vendor::Codex => &self.codex,
        }
        .lock()
        .unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn status(&self, vendor: Vendor, id: &str) -> Value {
        let flows = self.lock(vendor);
        let mut result = flows
            .states
            .get(id)
            .cloned()
            .unwrap_or_else(|| json!({"state":"idle"}));
        if let Some(pending) = flows.pending.as_ref().filter(|p| p.id == id) {
            result["oauthUrl"] = json!(pending.url);
        }
        result
    }

    pub(super) async fn cancel(&self, vendor: Vendor, id: &str) {
        let pending = {
            let mut flows = self.lock(vendor);
            flows.states.remove(id);
            if flows.pending.as_ref().is_some_and(|p| p.id == id) {
                flows.pending.take()
            } else {
                None
            }
        };
        if let Some(pending) = pending {
            pending.task.abort();
            let _ = pending.task.await;
        }
    }

    pub(super) fn paste(&self, vendor: Vendor, id: &str, body: &Value) -> (u16, Value) {
        let flows = self.lock(vendor);
        if flows
            .states
            .get(id)
            .is_some_and(|s| s["state"] == "complete")
        {
            return (
                200,
                json!({"ok":true,"accountId":id,"state":"complete","accepted":false}),
            );
        }
        let Some(pending) = flows.pending.as_ref().filter(|p| p.id == id) else {
            return (
                409,
                json!({"ok":false,"error":"没有等待中的登录，请先点「重新登录」"}),
            );
        };
        let raw = ["callback", "url", "code"]
            .iter()
            .filter_map(|key| body.get(*key))
            .find(|value| !value.is_null())
            .and_then(Value::as_str)
            .filter(|raw| !raw.trim().is_empty());
        let Some(raw) = raw else {
            return (
                400,
                json!({"ok":false,"error":"请粘贴浏览器地址栏里的完整链接，或授权码 code#state"}),
            );
        };
        match pending.callback.parse_paste(raw) {
            Ok(code) if pending.callback.submit(Ok(code.clone())) => (
                200,
                json!({"ok":true,"accountId":id,"state":"pending","accepted":true}),
            ),
            Ok(_) => (
                400,
                json!({"ok":false,"error":"this sign-in is over; start it again"}),
            ),
            Err(error) => (400, json!({"ok":false,"error":error})),
        }
    }

    /// The caller holds the account write lock. A superseded task cannot write
    /// its credentials after a delete or after a replacement flow is installed.
    pub(super) async fn begin(
        &self,
        app: &Arc<App>,
        vendor: Vendor,
        id: &str,
    ) -> Result<(String, bool), String> {
        let previous = {
            let mut flows = self.lock(vendor);
            if let Some(current) = flows.pending.take() {
                if current.id == id {
                    let url = current.url.clone();
                    flows.pending = Some(current);
                    return Ok((url, true));
                }
                flows.states.insert(
                    current.id.clone(),
                    json!({"state":"error","error":"superseded by a newer login"}),
                );
                Some(current)
            } else {
                None
            }
        };
        if let Some(previous) = previous {
            previous.task.abort();
            let _ = previous.task.await;
        }
        let setup = prepare(vendor).await;
        let (listener, redirect, url, verifier, state, path) = match setup {
            Ok(setup) => setup,
            Err(error) => {
                self.lock(vendor)
                    .states
                    .insert(id.to_owned(), json!({"state":"error","error":error}));
                return Err(error);
            }
        };
        let port = listener
            .local_addr()
            .map_err(|_| "callback listener unavailable")?
            .port();
        let (sender, receiver) = oneshot::channel();
        let callback = Callback {
            port,
            path,
            state,
            submission: Arc::new(Mutex::new(Some(sender))),
        };
        let task = tokio::spawn(run_flow(
            Arc::clone(app),
            vendor,
            id.to_owned(),
            callback.clone(),
            listener,
            receiver,
            redirect,
            verifier,
        ));
        let mut flows = self.lock(vendor);
        flows
            .states
            .insert(id.to_owned(), json!({"state":"pending"}));
        flows.pending = Some(Pending {
            id: id.to_owned(),
            url: url.clone(),
            callback,
            task,
        });
        Ok((url, false))
    }
}

fn nonce(size: usize) -> Result<String, String> {
    let mut bytes = vec![0; size];
    getrandom::fill(&mut bytes).map_err(|_| "cannot generate OAuth nonce")?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

async fn prepare(
    vendor: Vendor,
) -> Result<(TcpListener, String, String, String, String, &'static str), String> {
    let ports: &[u16] = if vendor == Vendor::Claude {
        &[54545]
    } else {
        &[1455, 1457]
    };
    let mut listener = None;
    for port in ports {
        match TcpListener::bind((Ipv4Addr::LOCALHOST, *port)).await {
            Ok(socket) => {
                listener = Some(socket);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => continue,
            Err(error) => return Err(format!("无法监听回调端口 {port}：{error}")),
        }
    }
    let listener = listener.ok_or("登录回调端口已被占用")?;
    let verifier = nonce(32)?;
    let state = nonce(24)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let (auth, client, redirect, path, scope) = match vendor {
        Vendor::Claude => (
            "https://claude.ai/oauth/authorize", CLAUDE_CLIENT, CLAUDE_REDIRECT.to_owned(), "/callback",
            "user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload"
        ),
        Vendor::Codex => (
            "https://auth.openai.com/oauth/authorize", CODEX_CLIENT,
            format!("http://127.0.0.1:{}/auth/callback", listener.local_addr().map_err(|_| "callback listener unavailable")?.port()),
            "/auth/callback", "openid profile email offline_access api.connectors.read api.connectors.invoke"
        ),
    };
    let mut authorize = Url::parse(auth).map_err(|_| "invalid authorization URL")?;
    {
        let mut query = authorize.query_pairs_mut();
        query.extend_pairs([
            ("client_id", client),
            ("response_type", "code"),
            ("redirect_uri", &redirect),
            ("scope", scope),
            ("state", &state),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        if vendor == Vendor::Claude {
            query.append_pair("code", "true");
        } else {
            query.extend_pairs([
                ("id_token_add_organizations", "true"),
                ("codex_cli_simplified_flow", "true"),
                ("originator", "codex_cli_rs"),
            ]);
        }
    }
    Ok((listener, redirect, authorize.into(), verifier, state, path))
}

#[allow(clippy::too_many_arguments)]
// OAuth flow carries the listener, verifier, state, and vendor context in one call
async fn run_flow(
    app: Arc<App>,
    vendor: Vendor,
    id: String,
    callback: Callback,
    listener: TcpListener,
    receiver: oneshot::Receiver<Result<String, String>>,
    redirect: String,
    verifier: String,
) {
    let reply = {
        let router = Router::new()
            .route(callback.path, get(browser_callback))
            .with_state(callback.clone());
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let server = axum::serve(listener, router)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .into_future();
        tokio::pin!(server);
        let reply = tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(300), receiver) => result.ok().and_then(Result::ok),
            _ = &mut server => return fail_listener(app, vendor, id, &callback.state).await,
        };
        let _ = shutdown_tx.send(());
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut server).await;
        reply
    };
    let credential = match reply {
        Some(Ok(code)) => {
            exchange(
                &app,
                vendor,
                &id,
                &code,
                &callback.state,
                &redirect,
                &verifier,
            )
            .await
        }
        Some(Err(error)) => Err(error),
        _ => Err("login timed out waiting for the browser callback".into()),
    };
    let _write = app.account_write.lock().await;
    let _credential = super::refresh::credential_write(&app, vendor, &id).await;
    let flows = &app.account_subscription.logins;
    {
        let current = flows.lock(vendor);
        if !current
            .pending
            .as_ref()
            .is_some_and(|p| p.callback.state == callback.state)
        {
            return;
        }
    }
    let credential = if vendor == Vendor::Claude && credential.is_ok() {
        super::refresh::clear_isolated_claude(&app.home_dir, &id)
            .await
            .and(credential)
    } else {
        credential
    };
    let home = app.home_dir.clone();
    let account = id.clone();
    let saved = super::blocking(move || {
        let (data, email) = credential?;
        let root = multicc_core::account_subscription::official_root(&home);
        if !vendor.exists(&root, &account) {
            return Err("account not found".into());
        }
        let file = vendor.file(&root, &account)?;
        accounts::credential(
            &file,
            if vendor == Vendor::Claude {
                "patchJson"
            } else {
                "writeJson"
            },
            Some(data),
            vendor == Vendor::Claude,
            None,
        )?;
        Ok(email)
    })
    .await;
    let refresh_models = {
        let mut current = flows.lock(vendor);
        current.pending = None;
        current.states.insert(
            id.clone(),
            match saved {
                Ok(email) => {
                    super::refresh::forget(&app, vendor, &id);
                    json!({"state":"complete","email":email})
                }
                Err(error) => json!({"state":"error","error":error}),
            },
        );
        vendor == Vendor::Codex && current.states[&id]["state"] == "complete"
    };
    drop(_write);
    if refresh_models {
        super::refresh::refresh_codex_models(&app, &id).await;
    }
}

async fn fail_listener(app: Arc<App>, vendor: Vendor, id: String, generation: &str) {
    let _write = app.account_write.lock().await;
    let mut flows = app.account_subscription.logins.lock(vendor);
    if flows
        .pending
        .as_ref()
        .is_some_and(|p| p.callback.state == generation)
    {
        flows.pending = None;
        flows.states.insert(
            id,
            json!({"state":"error","error":"callback listener unavailable"}),
        );
    }
}

async fn exchange(
    app: &App,
    vendor: Vendor,
    id: &str,
    code: &str,
    state: &str,
    redirect: &str,
    verifier: &str,
) -> Result<(Value, String), String> {
    let (url, content_type, body) = if vendor == Vendor::Claude {
        (
            "https://platform.claude.com/v1/oauth/token",
            "application/json",
            json!({
                "grant_type":"authorization_code","code":code,"redirect_uri":redirect,
                "client_id":CLAUDE_CLIENT,"code_verifier":verifier,"state":state
            })
            .to_string(),
        )
    } else {
        let body = form_urlencoded::Serializer::new(String::new())
            .extend_pairs([
                ("grant_type", "authorization_code"),
                ("code", code),
                ("redirect_uri", redirect),
                ("client_id", CODEX_CLIENT),
                ("code_verifier", verifier),
            ])
            .finish();
        (
            "https://auth.openai.com/oauth/token",
            "application/x-www-form-urlencoded",
            body,
        )
    };
    let bound = super::refresh::account_outbound(app, vendor, id).await?;
    let request = crate::outbound::Request {
        method: axum::http::Method::POST,
        url: Url::parse(url).map_err(|_| "invalid token endpoint")?,
        headers: vec![
            ("content-type".into(), content_type.into()),
            ("accept".into(), "application/json".into()),
            (
                "user-agent".into(),
                if vendor == Vendor::Claude {
                    "axios/1.15.2"
                } else {
                    "codex_cli_rs"
                }
                .into(),
            ),
        ],
        body: Some(body.into_bytes()),
        timeout: Duration::from_secs(30),
        follow_redirects: false,
        max_body: Some(1024 * 1024),
    };
    let response = bound
        .as_ref()
        .unwrap_or(&app.outbound)
        .send(request)
        .await
        .map_err(|_| "OAuth token request failed")?;
    if response.status != 200 {
        return Err(format!("token endpoint HTTP {}", response.status));
    }
    let token: Value =
        serde_json::from_slice(&response.body).map_err(|_| "token endpoint returned non-JSON")?;
    let access = token["access_token"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or("token response missing access_token")?;
    let refresh = token["refresh_token"].as_str().unwrap_or("");
    let now = chrono::Utc::now();
    if vendor == Vendor::Claude {
        let expires = token["expires_in"].as_i64().unwrap_or(0);
        let expiry = chrono::Duration::try_seconds(expires)
            .and_then(|span| now.checked_add_signed(span))
            .unwrap_or(now);
        let email = token["account"]["email_address"].as_str().unwrap_or("");
        let data = json!({
            "access_token":access,"refresh_token":refresh,"expired":iso(expiry),"last_refresh":iso(now),
            "email":email,"account_uuid":token["account"]["uuid"].as_str().unwrap_or(""),
            "organization_uuid":token["organization"]["uuid"].as_str().unwrap_or(""),
            "organization_name":token["organization"]["name"].as_str().unwrap_or(""),
            "source":"login","importedRefreshHash":null
        });
        return Ok((data, email.to_owned()));
    }
    if refresh.trim().is_empty() {
        return Err("token response missing refresh_token".into());
    }
    let identity = token["id_token"].as_str().unwrap_or("");
    let claims = multicc_core::provider_credentials::jwt(identity);
    let email = claims["email"].as_str().unwrap_or("");
    let mut tokens = json!({"id_token":identity,"access_token":access,"refresh_token":refresh});
    if let Some(account) = claims["https://api.openai.com/auth"]["chatgpt_account_id"]
        .as_str()
        .filter(|s| !s.is_empty())
    {
        tokens["account_id"] = json!(account);
    }
    Ok((
        json!({"auth_mode":"chatgpt","OPENAI_API_KEY":null,"tokens":tokens,"last_refresh":iso(now)}),
        email.to_owned(),
    ))
}

pub(super) fn iso(now: chrono::DateTime<chrono::Utc>) -> String {
    now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasted_callbacks_require_the_current_listener_and_state() {
        let (sender, mut receiver) = oneshot::channel();
        let callback = Callback {
            port: 1457,
            path: "/auth/callback",
            state: "current-state".into(),
            submission: Arc::new(Mutex::new(Some(sender))),
        };
        assert_eq!(
            callback
                .parse_paste("http://127.0.0.1:1455/auth/callback?code=code&state=current-state"),
            Err("that address is from a different sign-in (port mismatch)")
        );
        assert_eq!(callback.parse_paste("code#old-state"), Err(STATE_MISMATCH));
        assert!(callback
            .parse_paste("https://example.com:1457/auth/callback?code=code&state=current-state")
            .is_err());
        assert_eq!(
            callback.parse_paste("http://localhost:1457/auth/callback?code=code"),
            Err("that callback address has no state to verify")
        );
        let code = callback.parse_paste("code#current-state").unwrap();
        assert!(callback.submit(Ok(code)));
        assert!(!callback.submit(Ok("second".into())));
        assert_eq!(receiver.try_recv().unwrap(), Ok("code".into()));
    }
}
