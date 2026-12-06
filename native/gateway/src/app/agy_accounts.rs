//! `/api/agy/accounts*` — Antigravity multi-account switching.
//!
//! agy keeps its whole login in `$HOME/.gemini` and honours `HOME`, so an
//! account is just another HOME directory. The storage rules live in
//! [`multicc_core::agy_accounts`]; this cluster owns the routes.
//!
//! Every mutation drops the catalog and quota caches: both are keyed on the
//! signed-in account, and a stale 10-minute catalog would otherwise keep
//! showing the previous account after a switch.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use axum::body::Body;
use axum::http::{Method, Response};
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::App;
use multicc_core::agy_accounts as store;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    ListGet,
    CreatePost,
    CreateRemotePost,
    ImportPost,
    DeactivatePost,
    ActivatePost,
    RemoteLoginStartPost,
    RemoteLoginCallbackPost,
    RemoteLoginStatusGet,
    TestRemotePost,
    RelaySharePost,
    RelayImportCodeGet,
    SshSharePreflightGet,
    SshSharePost,
    SshShareDelete,
    UpdateRemotePatch,
    ReleasePost,
    Delete,
    MutagenStatusGet,
    MutagenInstallPost,
    Options,
}

struct Layer {
    segs: &'static [&'static str],
    method: &'static str,
    kind: Route,
}

/// `:id` matches any non-empty segment, like Express's default `:param`. The
/// literal layers must stay ahead of the parameterised one on any shared shape.
static LAYERS: &[Layer] = &[
    Layer {
        segs: &["agy", "accounts"],
        method: "GET",
        kind: Route::ListGet,
    },
    Layer {
        segs: &["agy", "accounts"],
        method: "POST",
        kind: Route::CreatePost,
    },
    Layer {
        segs: &["agy", "accounts", "remote"],
        method: "POST",
        kind: Route::CreateRemotePost,
    },
    Layer {
        segs: &["agy", "accounts", "import"],
        method: "POST",
        kind: Route::ImportPost,
    },
    Layer {
        segs: &["agy", "accounts", "deactivate"],
        method: "POST",
        kind: Route::DeactivatePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "activate"],
        method: "POST",
        kind: Route::ActivatePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "remote-login"],
        method: "POST",
        kind: Route::RemoteLoginStartPost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "remote-login-callback"],
        method: "POST",
        kind: Route::RemoteLoginCallbackPost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "remote-login-status"],
        method: "GET",
        kind: Route::RemoteLoginStatusGet,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "test"],
        method: "POST",
        kind: Route::TestRemotePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "relay-share"],
        method: "POST",
        kind: Route::RelaySharePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "relay-import-code"],
        method: "GET",
        kind: Route::RelayImportCodeGet,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "ssh-share", "preflight"],
        method: "GET",
        kind: Route::SshSharePreflightGet,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "ssh-share"],
        method: "POST",
        kind: Route::SshSharePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "ssh-shares", ":shareId"],
        method: "DELETE",
        kind: Route::SshShareDelete,
    },
    Layer {
        segs: &["agy", "accounts", ":id"],
        method: "PATCH",
        kind: Route::UpdateRemotePatch,
    },
    Layer {
        segs: &["agy", "accounts", ":id", "release"],
        method: "POST",
        kind: Route::ReleasePost,
    },
    Layer {
        segs: &["agy", "accounts", ":id"],
        method: "DELETE",
        kind: Route::Delete,
    },
    Layer {
        segs: &["agy", "mutagen", "status"],
        method: "GET",
        kind: Route::MutagenStatusGet,
    },
    Layer {
        segs: &["agy", "mutagen", "install"],
        method: "POST",
        kind: Route::MutagenInstallPost,
    },
];

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn layer_matches(layer: &Layer, parts: &[&str]) -> bool {
    layer.segs.len() == parts.len()
        && layer.segs.iter().zip(parts).all(|(name, part)| {
            if name.starts_with(':') {
                !part.is_empty()
            } else {
                part.eq_ignore_ascii_case(name)
            }
        })
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if method.as_str() == "OPTIONS" {
        return LAYERS
            .iter()
            .any(|layer| layer_matches(layer, &parts))
            .then_some(Route::Options);
    }
    let wanted = if method.as_str() == "HEAD" {
        "GET"
    } else {
        method.as_str()
    };
    LAYERS
        .iter()
        .find(|layer| layer.method == wanted && layer_matches(layer, &parts))
        .map(|layer| layer.kind)
}

/// Express's automatic `OPTIONS` answer: this cluster's own `Allow` share.
pub fn options_share(path: &str) -> Option<String> {
    let parts = segments(path)?;
    let mut methods: Vec<&'static str> = Vec::new();
    let mut matched = false;
    for layer in LAYERS {
        if !layer_matches(layer, &parts) {
            continue;
        }
        matched = true;
        if !methods.contains(&layer.method) {
            methods.push(layer.method);
        }
        if layer.method == "GET" && !methods.contains(&"HEAD") {
            methods.push("HEAD");
        }
    }
    matched.then(|| methods.join(","))
}

/// The machine's home. Everything under `~/.multicc/official-accounts/agy` is
/// addressed relative to it; honors `MULTICC_AGY_ACCOUNTS_HOME` then `app.home_dir`.
fn home_dir(app: &App) -> Option<PathBuf> {
    std::env::var_os("MULTICC_AGY_ACCOUNTS_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            (!app.home_dir.as_os_str().is_empty()).then(|| app.home_dir.clone())
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .or_else(|| std::env::var_os("USERPROFILE").filter(|value| !value.is_empty()))
                .map(PathBuf::from)
        })
}

/// `/api/agy/accounts/:id` → `id`. Only called for the two routes whose shape
/// already ends in `:id`, so the literal siblings cannot reach it.
fn account_id_in(path: &str) -> Option<String> {
    let parts = segments(path)?;
    let named = |index: usize, name: &str| {
        parts
            .get(index)
            .is_some_and(|part| part.eq_ignore_ascii_case(name))
    };
    if named(0, "agy") && named(1, "accounts") {
        return parts.get(2).map(|id| (*id).to_owned());
    }
    None
}

fn account_id(ctx: &RequestCtx) -> Option<String> {
    account_id_in(&ctx.path)
}

/// `/api/agy/accounts/:id/ssh-shares/:shareId` → `shareId`.
fn share_id_in(path: &str) -> Option<String> {
    let parts = segments(path)?;
    let named = |index: usize, name: &str| {
        parts
            .get(index)
            .is_some_and(|part| part.eq_ignore_ascii_case(name))
    };
    if named(0, "agy") && named(1, "accounts") && named(3, "ssh-shares") {
        return parts.get(4).map(|id| (*id).to_owned());
    }
    None
}

async fn state_with_mutagen(home: &Path) -> Value {
    let mut accounts = store::list_accounts(home);
    for acct in &mut accounts {
        if acct.get("kind").and_then(Value::as_str) == Some(store::KIND_REMOTE) {
            if let Some(id) = acct.get("id").and_then(Value::as_str).map(str::to_owned) {
                let login = crate::agy_remote_login::login_status(&id).await;
                if let Some(obj) = acct.as_object_mut() {
                    obj.insert("login".to_string(), login);
                }
            }
        }
    }
    json!({
        "accounts": accounts,
        "active": store::active_id(home).map_or(Value::Null, |id| json!(id)),
        "local": store::local_status(home),
        "isolationMode": store::isolation_mode(),
        "mutagen": crate::agy_remote_bridge::mutagen_status_for(Some(home)).await,
        "cli": super::agy_catalog::local_cli_status(),
    })
}

/// Drop the account-keyed caches after any write, so the next catalog/quota
/// read reflects the new active account.
async fn invalidate_spawn_caches() {
    super::agy_catalog::invalidate().await;
    super::agy_quota::invalidate().await;
}

/// The standalone Provider and AGY routes and relay authorization share this
/// transaction, including the existing seal key and cross-process file lock.
/// Callers can hold `App::providers_write` while invoking it.
pub(crate) async fn relay_share_operation(
    app: &App,
    op: &str,
    input: Value,
) -> Result<Value, String> {
    static OPERATIONS: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();
    let turn = Arc::clone(OPERATIONS.get_or_init(Default::default))
        .lock_owned()
        .await;
    let file = app.data_root.join("provider-relay-shares.json");
    let operation = op.to_owned();
    tokio::task::spawn_blocking(move || {
        // The worker holds its turn until it finishes even if the caller drops
        // the future while the store is committing.
        let _turn = turn;
        let mut shares = multicc_core::relay_shares::Store::open(file, None)?;
        let result = shares.run(
            &operation,
            &multicc_core::js::from_serde(&input),
            super::now_ms() as f64,
        )?;
        Ok(multicc_core::js::to_serde(&result))
    })
    .await
    .map_err(|_| "relay operation interrupted".to_owned())?
}

type RelayShareError = (u16, String);

const RELAY_CREATE_FAILED: &str = "生成反重力借道分享码失败";
const RELAY_UNAVAILABLE: &str = "借道分享服务暂不可用";
const RELAY_TOKEN_ERROR: &str = "共享凭据必须为 8–128 位无空格 ASCII 字符";

fn relay_create_error(error: &str) -> RelayShareError {
    let (code, detail) = error.split_once(':').unwrap_or((error, ""));
    let message = match code {
        "RELAY_TOKEN_INVALID" => RELAY_TOKEN_ERROR.to_owned(),
        code if code.starts_with("RELAY_") => {
            multicc_core::public_safety::public_error(Some(detail.trim()), RELAY_CREATE_FAILED)
        }
        _ => multicc_core::public_safety::public_error(Some(error), RELAY_CREATE_FAILED),
    };
    (400, message)
}

async fn create_relay_share(app: &App, host: u16, input: Value) -> Result<Value, RelayShareError> {
    if !app.node_enabled {
        return relay_share_operation(app, "create", input)
            .await
            .map_err(|error| relay_create_error(&error));
    }
    let mut payload = input;
    let fields = payload
        .as_object_mut()
        .expect("relay create input is an object");
    let id = fields
        .shift_remove("providerId")
        .expect("relay create input has a provider id");
    fields.insert("id".into(), id);
    fields.insert("op".into(), json!("relayShareCreate"));
    let answer = crate::host_port::call(host, "/api/__host/providers", &payload)
        .await
        .map_err(|_| (503, RELAY_UNAVAILABLE.to_owned()))?;
    if answer["ok"] == true {
        Ok(answer)
    } else {
        let message = answer
            .pointer("/error/message")
            .and_then(Value::as_str)
            .unwrap_or(RELAY_CREATE_FAILED);
        Err((400, message.to_owned()))
    }
}

fn release_failure(ctx: &RequestCtx, error: &str) -> Response<Body> {
    let (status, code, message) = if error.starts_with("SESSION_COMMIT_UNCERTAIN") {
        (
            500,
            "session_commit_uncertain",
            "Could not confirm the session commit",
        )
    } else if error.starts_with("SESSION_REVISION_CONFLICT")
        || error.starts_with("STATE_WRITE_CONFLICT")
        || error == "session is still active"
    {
        (
            409,
            "session_revision_conflict",
            "Account references changed or are busy",
        )
    } else {
        (
            500,
            "session_release_failed",
            "Could not release account references",
        )
    };
    express::json(ctx, status, &json!({"error":message,"code":code}), &[])
}

/// Revoke shares after deletion. The native branch releases session bindings
/// before deletion, while the compatibility host retains its cleanup order.
async fn clean_deleted_account(app: &App, ctx: &RequestCtx, host: u16, id: &str) {
    if !app.node_enabled {
        let _ = relay_share_operation(
            app,
            "revokeProvider",
            json!({"appType":"agy","providerId":id}),
        )
        .await;
        return;
    }
    if host == 0 {
        return;
    }
    let _ = super::session_routes::call(
        ctx,
        host,
        json!({"op":"agy-release-account","method":"POST","id":id,"body":{}}),
    )
    .await;
    if let Ok(answer) = crate::host_port::call(
        host,
        "/api/__host/providers",
        &json!({"op":"relaySharesList","appType":"agy","providerId":id}),
    )
    .await
    {
        for share in answer["shares"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|share| share["status"] == "active")
        {
            if let Some(share_id) = share["id"].as_str() {
                let _ = crate::host_port::call(
                    host,
                    "/api/__host/providers",
                    &json!({"op":"relayShareRevoke","id":share_id}),
                )
                .await;
            }
        }
    }
}

pub async fn handle(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    body: &Value,
    host: u16,
) -> Response<Body> {
    let Some(home) = home_dir(app) else {
        return express::json(
            ctx,
            500,
            &json!({ "error": "无法定位 HOME，反重力账号不可用" }),
            &[],
        );
    };
    let label = || {
        body.get("label")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    let failure =
        |status: u16, error: String| express::json(ctx, status, &json!({ "error": error }), &[]);
    match route {
        Route::ListGet => {
            crate::egress_runtime::publish_host_runtime_manifest(&home);
            express::json(
                ctx,
                200,
                &state_with_mutagen(&home).await,
                &[("Cache-Control", "no-store")],
            )
        }
        Route::MutagenStatusGet => express::json(
            ctx,
            200,
            &crate::agy_remote_bridge::mutagen_status_for(Some(&home)).await,
            &[("Cache-Control", "no-store")],
        ),
        Route::MutagenInstallPost => {
            match crate::agy_remote_bridge::install_managed_mutagen().await {
                Ok(mutagen) => {
                    let mut out = state_with_mutagen(&home).await;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("mutagen".to_string(), mutagen);
                    }
                    express::json(ctx, 200, &out, &[("Cache-Control", "no-store")])
                }
                Err(error) => failure(500, error),
            }
        }
        Route::CreatePost => {
            crate::egress_runtime::publish_host_runtime_manifest(&home);
            let result = store::create_account_with_egress(
                &home,
                &label(),
                "created",
                body.get("egressBinding"),
            );
            match result {
                Ok(created) => {
                    invalidate_spawn_caches().await;
                    let mut out = state_with_mutagen(&home).await;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("created".to_string(), created);
                    }
                    express::json(ctx, 200, &out, &[("Cache-Control", "no-store")])
                }
                Err(error) => failure(400, error),
            }
        }
        Route::CreateRemotePost => {
            // 标准 Host/Client 分离：远端引用账号绝不接受 Client 侧 egressBinding，
            // 出口 IP 严格由远端 Host（VPS 的 MultiCC）账号自身绑定与解析。
            let raw_remote = body.get("remote").unwrap_or(body);
            match store::create_remote_account(&home, &label(), raw_remote) {
                Ok(created) => {
                    invalidate_spawn_caches().await;
                    let mut out = state_with_mutagen(&home).await;
                    if let Some(obj) = out.as_object_mut() {
                        obj.insert("created".to_string(), created);
                    }
                    express::json(ctx, 200, &out, &[("Cache-Control", "no-store")])
                }
                Err(error) => failure(400, error),
            }
        }
        Route::UpdateRemotePatch => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let has_remote_fields = body.get("remote").is_some() || body.get("sshTarget").is_some();
            if has_remote_fields {
                let raw_remote = body.get("remote").unwrap_or(body);
                let next_label = body.get("label").and_then(Value::as_str);
                if let Err(error) = store::update_remote_account(&home, &id, next_label, raw_remote)
                {
                    return failure(400, error);
                }
            }
            if body.get("egressBinding").is_some() || !has_remote_fields {
                if let Err(error) =
                    store::update_account_egress(&home, &id, body.get("egressBinding"))
                {
                    return failure(400, error);
                }
            }
            invalidate_spawn_caches().await;
            express::json(
                ctx,
                200,
                &state_with_mutagen(&home).await,
                &[("Cache-Control", "no-store")],
            )
        }
        Route::TestRemotePost => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let Some((_, remote)) = store::get_remote_account(&home, &id) else {
                return failure(404, "未找到对应的远端 VPS 反重力账号".to_owned());
            };
            let result = crate::agy_remote_bridge::probe_remote_target(&remote).await;
            express::json(ctx, 200, &result, &[("Cache-Control", "no-store")])
        }
        Route::RelaySharePost => {
            let _account = app.account_write.lock().await;
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let Some(acct_label) = store::get_local_account_label(&home, &id) else {
                return failure(
                    404,
                    "仅支持为本机（Host）反重力账号生成借道分享码".to_owned(),
                );
            };
            let Some(urls) = multicc_core::provider_registry::relay_share_urls(
                "agy",
                &id,
                body.get("publicBaseUrl"),
            ) else {
                return failure(400, "publicBaseUrl 必须是合法的 http(s) 地址".to_owned());
            };
            let relay_name = format!("{acct_label} · 反重力共享");
            let mut input = json!({"appType":"agy","providerId":id,"providerName":acct_label,
                "publicBaseUrl":urls.base,"relayBaseUrl":urls.relay_base_url,"mode":"cli"});
            for key in ["token", "label"] {
                if let Some(value) = body.get(key) {
                    input[key] = value.clone();
                }
            }
            match create_relay_share(app, host, input).await {
                Ok(data) => {
                    let share = &data["share"];
                    let (Some(share_id), Some(credential)) =
                        (share["id"].as_str(), data["credential"].as_str())
                    else {
                        return failure(500, RELAY_CREATE_FAILED.to_owned());
                    };
                    let code = multicc_core::provider_registry::encode_relay_share_code(
                        &relay_name,
                        "agy",
                        &urls.relay_base_url,
                        &[],
                        share_id,
                        credential,
                        "cli",
                    );
                    express::json(
                        ctx,
                        200,
                        &json!({"ok":true,"code":code,"baseUrl":urls.relay_base_url,"share":share}),
                        &[("Cache-Control", "no-store")],
                    )
                }
                Err((status, message)) => failure(status, message),
            }
        }
        Route::RelayImportCodeGet => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            match store::get_relay_import_code(&home, &id) {
                Ok((code, base_url)) => express::json(
                    ctx,
                    200,
                    &json!({ "ok": true, "code": code, "baseUrl": base_url }),
                    &[("Cache-Control", "no-store")],
                ),
                Err(error) => failure(400, error),
            }
        }
        Route::SshSharePreflightGet => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            express::json(
                ctx,
                200,
                &multicc_core::ssh_share::preflight_for_account(&home, Some(&id)),
                &[("Cache-Control", "no-store")],
            )
        }
        Route::SshSharePost => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let Some(acct_label) = store::get_local_account_label(&home, &id) else {
                return failure(
                    404,
                    "仅支持为本机（Host）反重力账号生成 SSH 借用码".to_owned(),
                );
            };
            let request = multicc_core::ssh_share::ShareRequest {
                account_id: &id,
                account_label: &acct_label,
                ssh_target: body.get("sshTarget").and_then(Value::as_str).unwrap_or(""),
                ssh_port: body
                    .get("sshPort")
                    .and_then(Value::as_u64)
                    .and_then(|port| u16::try_from(port).ok()),
                file_mode: body.get("fileMode").and_then(Value::as_str),
                label: body.get("label").and_then(Value::as_str).unwrap_or(""),
                models: &[],
                install: body
                    .get("install")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                restrict_from: body.get("restrictFrom").and_then(Value::as_str),
            };
            match multicc_core::ssh_share::create_share(&home, &request) {
                Ok(created) => express::json(
                    ctx,
                    200,
                    &json!({
                        "ok": true,
                        "code": created.code,
                        "share": created.share,
                        "authorizedKeysLine": created.authorized_keys_line,
                    }),
                    &[("Cache-Control", "no-store")],
                ),
                Err(error) => failure(400, error),
            }
        }
        Route::SshShareDelete => {
            let Some(share_id) = share_id_in(&ctx.path) else {
                return failure(400, "invalid share id".to_owned());
            };
            match multicc_core::ssh_share::revoke_share(&home, &share_id) {
                Ok(true) => express::json(
                    ctx,
                    200,
                    &json!({ "ok": true, "shares": multicc_core::ssh_share::list_shares(&home, None).unwrap_or_default() }),
                    &[("Cache-Control", "no-store")],
                ),
                Ok(false) => failure(404, "未找到这条 SSH 借用记录".to_owned()),
                Err(error) => failure(400, error),
            }
        }
        Route::RemoteLoginStartPost => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            match store::resolve_account(&home, Some(&id)) {
                Ok(Some(store::ResolvedAgyAccount::Local {
                    home: account_home,
                    egress_binding,
                })) => {
                    match crate::agy_remote_login::start_local_login(
                        &home,
                        &id,
                        &account_home,
                        egress_binding.as_ref(),
                    )
                    .await
                    {
                        Ok(payload) => {
                            express::json(ctx, 200, &payload, &[("Cache-Control", "no-store")])
                        }
                        Err(crate::agy_remote_login::StartLocalLoginError::AgyNotInstalled) => {
                            express::json(
                                ctx,
                                400,
                                &json!({
                                    "error": "本机尚未安装 Antigravity CLI（agy），请先安装后再进行网页授权登录",
                                    "code": "agy_not_installed",
                                    "installCommand": super::agy_catalog::install_command(),
                                }),
                                &[("Cache-Control", "no-store")],
                            )
                        }
                        Err(crate::agy_remote_login::StartLocalLoginError::Message(error)) => {
                            failure(400, error)
                        }
                    }
                }
                Ok(Some(store::ResolvedAgyAccount::Remote { remote, .. })) => {
                    if remote.host_account_id.is_some() {
                        return failure(
                            400,
                            "该账号由远端 Host（VPS 的 MultiCC）管理，请在 Host 端完成登录与出口绑定"
                                .to_owned(),
                        );
                    }
                    match crate::agy_remote_login::start_login(&home, &id, &remote).await {
                        Ok(payload) => {
                            express::json(ctx, 200, &payload, &[("Cache-Control", "no-store")])
                        }
                        Err(error) => failure(400, error),
                    }
                }
                Ok(None) | Err(_) => failure(404, "未找到对应的反重力账号".to_owned()),
            }
        }
        Route::RemoteLoginCallbackPost => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let callback = body
                .get("callback")
                .and_then(Value::as_str)
                .or_else(|| body.get("code").and_then(Value::as_str))
                .unwrap_or("");
            match crate::agy_remote_login::submit_callback(&id, callback).await {
                Ok(payload) => express::json(ctx, 200, &payload, &[("Cache-Control", "no-store")]),
                Err(error) => failure(400, error),
            }
        }
        Route::RemoteLoginStatusGet => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            let payload = crate::agy_remote_login::login_status(&id).await;
            express::json(ctx, 200, &payload, &[("Cache-Control", "no-store")])
        }
        Route::ImportPost => match store::import_account_with_source(
            &home,
            &label(),
            body.get("source")
                .and_then(Value::as_str)
                .unwrap_or("import"),
        ) {
            Ok(created) => {
                invalidate_spawn_caches().await;
                // 与 create / create_remote 保持一致，回传 `created`，前端「导入并分享」要靠它拿到新账号 id。
                let mut out = state_with_mutagen(&home).await;
                if let Some(obj) = out.as_object_mut() {
                    obj.insert("created".to_string(), created);
                }
                express::json(ctx, 200, &out, &[("Cache-Control", "no-store")])
            }
            Err(error) => failure(400, error),
        },
        Route::ActivatePost => {
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            match store::set_active(&home, Some(&id)) {
                Ok(()) => {
                    invalidate_spawn_caches().await;
                    app.native_chat.notify_agy_default_changed().await;
                    express::json(
                        ctx,
                        200,
                        &state_with_mutagen(&home).await,
                        &[("Cache-Control", "no-store")],
                    )
                }
                Err(error) => failure(400, error),
            }
        }
        Route::DeactivatePost => match store::set_active(&home, None) {
            Ok(()) => {
                invalidate_spawn_caches().await;
                app.native_chat.notify_agy_default_changed().await;
                express::json(
                    ctx,
                    200,
                    &state_with_mutagen(&home).await,
                    &[("Cache-Control", "no-store")],
                )
            }
            Err(error) => failure(500, error),
        },
        Route::ReleasePost => {
            let Some(id) = account_id(ctx)
                .and_then(|raw| super::download::decode_uri_component(&raw))
                .map(|id| multicc_core::js::serde::js_trim(&id).to_owned())
                .filter(|id| !id.is_empty())
            else {
                return failure(400, "invalid account id".to_owned());
            };
            let _account = app.account_write.lock().await;
            if app.node_enabled {
                return match super::session_routes::call(
                    ctx,
                    host,
                    json!({"op":"agy-release-account","method":"POST","id":id,"body":body}),
                )
                .await
                {
                    Ok(reply) => super::session_routes::relay(ctx, reply),
                    Err(response) => response,
                };
            }
            match super::session_routes::release_agy_account_references(app, &id).await {
                Ok(released) => express::json(
                    ctx,
                    200,
                    &json!({"ok":true,"releasedSessions":released}),
                    &[],
                ),
                Err(error) => release_failure(ctx, &error),
            }
        }
        Route::Delete => {
            let _account = app.account_write.lock().await;
            let Some(id) = account_id(ctx) else {
                return failure(400, "invalid account id".to_owned());
            };
            if !multicc_core::account_subscription::valid_account(&id) {
                return failure(400, "invalid account id".to_owned());
            }
            if !app.node_enabled {
                let home = home.clone();
                let account = id.clone();
                let exists = tokio::task::spawn_blocking(move || {
                    store::meta_file(&home, &account).is_some_and(|path| path.is_file())
                        || store::account_home(&home, &account).is_some_and(|path| path.is_dir())
                })
                .await;
                match exists {
                    Ok(true) => {}
                    Ok(false) => return failure(400, "unknown account".to_owned()),
                    Err(_) => return failure(500, "无法读取反重力账号".to_owned()),
                }
                if let Err(error) = super::session_routes::release_agy_account(app, &id).await {
                    return release_failure(ctx, &error);
                }
            }
            let delete_home = home.clone();
            let delete_id = id.clone();
            let deleted = tokio::task::spawn_blocking(move || {
                let _ = multicc_core::ssh_share::revoke_account_shares(&delete_home, &delete_id);
                store::delete_account(&delete_home, &delete_id)
            })
            .await;
            match deleted {
                Ok(Ok(())) => {
                    invalidate_spawn_caches().await;
                    app.native_chat.notify_agy_default_changed().await;
                    clean_deleted_account(app, ctx, host, &id).await;
                    express::json(
                        ctx,
                        200,
                        &state_with_mutagen(&home).await,
                        &[("Cache-Control", "no-store")],
                    )
                }
                Ok(Err(error)) => failure(400, error),
                Err(_) => failure(500, "删除反重力账号失败".to_owned()),
            }
        }
        Route::Options => {
            // The front door answers OPTIONS through `options_allow`; reaching
            // here means the union had a single source, which this cluster
            // answers with its own share.
            let allow = options_share(&ctx.path).unwrap_or_default();
            express::send(
                ctx,
                200,
                "text/html; charset=utf-8",
                allow.clone().into_bytes(),
                &[("Allow", allow.as_str())],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claims_the_account_shapes_and_nothing_else() {
        assert_eq!(
            claim(&Method::GET, "/api/agy/accounts"),
            Some(Route::ListGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/agy/accounts"),
            Some(Route::ListGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts"),
            Some(Route::CreatePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/import"),
            Some(Route::ImportPost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/deactivate"),
            Some(Route::DeactivatePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/0123456789abcdef/activate"),
            Some(Route::ActivatePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/0123456789abcdef/release"),
            Some(Route::ReleasePost)
        );
        assert_eq!(
            options_share("/api/agy/accounts/0123456789abcdef/release").as_deref(),
            Some("POST")
        );
        // 终端登录入口已移除：路由不再被认领。
        assert_eq!(
            claim(
                &Method::POST,
                "/api/agy/accounts/0123456789abcdef/login-terminal"
            ),
            None
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/remote"),
            Some(Route::CreateRemotePost)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/0123456789abcdef/test"),
            Some(Route::TestRemotePost)
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/agy/accounts/0123456789abcdef/remote-login"
            ),
            Some(Route::RemoteLoginStartPost)
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/agy/accounts/0123456789abcdef/remote-login-callback"
            ),
            Some(Route::RemoteLoginCallbackPost)
        );
        assert_eq!(
            claim(
                &Method::GET,
                "/api/agy/accounts/0123456789abcdef/remote-login-status"
            ),
            Some(Route::RemoteLoginStatusGet)
        );
        assert_eq!(
            claim(&Method::PATCH, "/api/agy/accounts/0123456789abcdef"),
            Some(Route::UpdateRemotePatch)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/agy/accounts/0123456789abcdef"),
            Some(Route::Delete)
        );
        assert_eq!(
            claim(&Method::GET, "/api/agy/mutagen/status"),
            Some(Route::MutagenStatusGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/agy/mutagen/install"),
            Some(Route::MutagenInstallPost)
        );
        // The quota and catalog clusters keep `/api/agy/quota` and
        // `/api/agy/models`; this cluster must not claim them.
        assert_eq!(claim(&Method::GET, "/api/agy/quota"), None);
        assert_eq!(claim(&Method::GET, "/api/agy/models"), None);
        // Shapes the retired Express router never registered.
        assert_eq!(
            claim(&Method::POST, "/api/agy/accounts/0123456789abcdef"),
            None
        );
        assert_eq!(claim(&Method::GET, "/api/agy/accounts/import"), None);
    }

    #[test]
    fn options_lists_each_path_methods() {
        assert_eq!(
            options_share("/api/agy/accounts").as_deref(),
            Some("GET,HEAD,POST")
        );
        // Express unions every layer whose shape matches, and `:id` matches
        // these literals too, so `PATCH,DELETE` are part of the answer.
        assert_eq!(
            options_share("/api/agy/accounts/import").as_deref(),
            Some("POST,PATCH,DELETE")
        );
        assert_eq!(
            options_share("/api/agy/accounts/remote").as_deref(),
            Some("POST,PATCH,DELETE")
        );
        assert_eq!(
            options_share("/api/agy/accounts/0123456789abcdef").as_deref(),
            Some("PATCH,DELETE")
        );
        assert_eq!(
            options_share("/api/agy/accounts/0123456789abcdef/login-terminal"),
            None
        );
        assert_eq!(
            options_share("/api/agy/accounts/0123456789abcdef/test").as_deref(),
            Some("POST")
        );
        assert_eq!(options_share("/api/agy/quota"), None);
    }

    #[test]
    fn account_id_reads_the_parameter_segment() {
        assert_eq!(
            account_id_in("/api/agy/accounts/0123456789abcdef/activate").as_deref(),
            Some("0123456789abcdef")
        );
        assert_eq!(
            account_id_in("/api/agy/accounts/0123456789abcdef").as_deref(),
            Some("0123456789abcdef")
        );
        assert_eq!(account_id_in("/api/agy/accounts"), None);
        assert_eq!(account_id_in("/api/agy/quota"), None);
    }

    #[test]
    fn claims_the_ssh_share_shapes() {
        assert_eq!(
            claim(
                &Method::POST,
                "/api/agy/accounts/0123456789abcdef/ssh-share"
            ),
            Some(Route::SshSharePost)
        );
        assert_eq!(
            claim(
                &Method::GET,
                "/api/agy/accounts/0123456789abcdef/ssh-share/preflight"
            ),
            Some(Route::SshSharePreflightGet)
        );
        assert_eq!(
            claim(
                &Method::DELETE,
                "/api/agy/accounts/0123456789abcdef/ssh-shares/feedfacefeedface"
            ),
            Some(Route::SshShareDelete)
        );
        // Reading a borrow code is not a thing; only issuing one is.
        assert_eq!(
            claim(&Method::GET, "/api/agy/accounts/0123456789abcdef/ssh-share"),
            None
        );
        assert_eq!(
            claim(
                &Method::POST,
                "/api/agy/accounts/0123456789abcdef/ssh-shares/feedfacefeedface"
            ),
            None
        );
        assert_eq!(
            options_share("/api/agy/accounts/0123456789abcdef/ssh-share").as_deref(),
            Some("POST")
        );
    }

    #[test]
    fn share_id_reads_the_parameter_segment() {
        assert_eq!(
            share_id_in("/api/agy/accounts/0123456789abcdef/ssh-shares/feedfacefeedface")
                .as_deref(),
            Some("feedfacefeedface")
        );
        assert_eq!(
            share_id_in("/api/agy/accounts/0123456789abcdef/ssh-share"),
            None
        );
        assert_eq!(share_id_in("/api/agy/accounts"), None);
    }
}
