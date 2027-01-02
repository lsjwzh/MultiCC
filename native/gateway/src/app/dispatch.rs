//! HTTP request dispatch for claimed native routes.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, Response};

use super::express::{self, RequestCtx};
use super::routing::{guard_segment, is_v1_path, options_allow, path_segments};
use super::*;

/// Express's automatic OPTIONS for a path several clusters registered routes
/// on: their registration-order `Allow` union. When the path sits under the
/// public-session access guard, that `app.use` layer runs before the automatic
/// answer, so an internal execution slot still gets the same 404 as a missing
/// session. The guard uses the same records as the session routes.
async fn auto_options(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let allow = options_allow(&ctx.path).unwrap_or_default();
    let Some(index) = guard_segment(&ctx.path) else {
        return options(ctx, &allow);
    };
    let parts = path_segments(&ctx.path).unwrap_or_default();
    let raw = parts.get(index).copied().unwrap_or("");
    if let Err(response) =
        session_admin::guard_public_path_native(app, ctx, raw, is_v1_path(&ctx.path)).await
    {
        return response;
    }
    options(ctx, &allow)
}

/// Express's automatic OPTIONS answer for a path with these methods.
pub(super) fn options(ctx: &RequestCtx, allow: &str) -> Response<Body> {
    express::send(
        ctx,
        200,
        "text/html; charset=utf-8",
        allow.as_bytes().to_vec(),
        &[("Allow", allow)],
    )
}

/// Standalone mode when a configured `ACCESS_TOKEN` failed validation so no
/// local authentication runtime was installed. Auth-gated routes fail closed
/// with 503 instead of silently degrading to tokenless access.
pub(crate) const AUTH_RUNTIME_UNAVAILABLE_BODY: &str = concat!(
    r#"{"error":"Authentication runtime is unavailable because ACCESS_TOKEN failed validation.","#,
    r#""code":"auth_runtime_unavailable"}"#
);

pub(crate) fn auth_runtime_unavailable() -> Response<Body> {
    Response::builder()
        .status(503)
        .header("Content-Type", "application/json")
        .header("Connection", "close")
        .body(Body::from(AUTH_RUNTIME_UNAVAILABLE_BODY))
        .expect("static response parts")
}

/// Answers `route`: the auth gate, then `express.json`, then the handler.
pub async fn handle(
    app: Arc<App>,
    route: Route,
    request: Request<Body>,
    client: SocketAddr,
) -> Response<Body> {
    if let Route::ExternalWorkspaces(route) = route {
        return external_workspaces::handle(app, route, request, client).await;
    }
    if let Route::Services(route) = route {
        return services::handle(app, route, request, client).await;
    }
    let (parts, body) = request.into_parts();
    let ctx = RequestCtx::new(&parts);
    // src/gateway-child.js hands Node the PROXY line's address text, which is
    // this Display form (IPv4-mapped IPv6 included).
    let peer = client.ip().to_string();
    // Relay reads use the same scoped grant owner as inference. Preserve the
    // original peer when the live host validates mcr1/fleet credentials.
    if matches!(route, Route::AgyRelayPing) {
        drop(body);
        return crate::ws_agy_relay::handle_ping(&app, &ctx, &peer).await;
    }
    if matches!(route, Route::AgyRelayQuota) {
        drop(body);
        return crate::ws_agy_relay::handle_quota(&app, &ctx, &peer).await;
    }
    if matches!(route, Route::AgyRelayModels) {
        drop(body);
        return crate::ws_agy_relay::handle_models(&app, &ctx, &peer).await;
    }
    if matches!(route, Route::ClaudeCliRelayPing) {
        drop(body);
        return crate::ws_claude_relay::handle_ping(&app, &ctx, &peer).await;
    }
    if matches!(route, Route::CodexCliRelayPing) {
        drop(body);
        return crate::ws_codex_relay::handle_ping(&app, &ctx, &peer).await;
    }
    if matches!(route, Route::ProviderRelay(_))
        || matches!(route, Route::ProviderBalance(route) if provider_balance::is_relay(route))
    {
        let admission = provider_relay::admission_for_app(&app, &ctx, &peer).await;
        let headers = match admission {
            Ok(admission) => admission.headers,
            Err(response) => return *response,
        };
        // These read routes were mounted before express.json; even POST quota
        // ignores its body. Parsing here would reject formerly accepted reads.
        drop(body);
        let mut response = match route {
            Route::ProviderRelay(route) => provider_relay::handle_native(&app, route, &ctx).await,
            Route::ProviderBalance(route) => provider_balance::handle(&app, route, &ctx).await,
            _ => unreachable!(),
        };
        provider_relay::append_headers(&mut response, &headers);
        return response;
    }
    if let Route::CrossMachine(cross_machine_dispatch::Route::InternalEventPost) = route {
        return cross_machine_dispatch::handle_internal_event(&app, &ctx, body, &peer).await;
    }
    // §8.1: every route below needs the authentication snapshot. With `--node`
    // it lives in the Node child; with `--no-node` the front door owns a local
    // copy when `.env` supplied an ACCESS_TOKEN. Only when neither owner exists
    // (no child, no valid token) does a route fail closed at once instead of
    // waiting out the control-stream timeout (3s) and reporting it as a generic
    // 503. `--node` keeps the old behavior exactly; the re-snapshots in
    // `auth.rs` are only reachable after this point, so they need no separate
    // guard.
    if !app.auth.has_local() {
        // `/healthz` and `/readyz` are public paths whose facts this process
        // owns, so a start with an invalid ACCESS_TOKEN still answers a
        // deployment's liveness and readiness probes. Everything else keeps
        // failing closed.
        if let Route::ServerCore(route) = route {
            if server_core::is_public_probe(route) {
                return server_core::handle_public_probe(&app, route, &ctx, &peer);
            }
        }
        return auth_runtime_unavailable();
    }
    let snapshot = match app.auth.snapshot().await {
        Ok(snapshot) => snapshot,
        Err(_) => return express::error(&ctx, 503, "authentication runtime unavailable"),
    };
    if snapshot.shutting_down
        && (ctx.path.to_ascii_lowercase().starts_with("/api/")
            || ctx.path.eq_ignore_ascii_case("/api"))
    {
        return express::json(
            &ctx,
            503,
            &http_gate::error_dto(
                "SERVER_SHUTTING_DOWN",
                "server is shutting down",
                &[],
                &ctx.ids,
            ),
            &[("Retry-After", "1")],
        );
    }
    if let Route::Auth(route) = route {
        return auth::handle(&app, route, &ctx, body, &peer, snapshot).await;
    }
    if let Route::SourceWorkspaces(route) = route {
        return source_workspaces::handle(&app, route, &ctx, &peer, body, snapshot).await;
    }
    // The share surface is exempt from the ordinary gate by token authority
    // (`/share/:token` and the `/api/share/:token/*` reads), so this cluster
    // decides public-vs-gated itself, exactly like `auth.rs`.
    if let Route::ShareMachine(route) = route {
        return share_machine_routes::handle(&app, route, &ctx, body, &peer, &snapshot).await;
    }
    if let Route::HostOps(route) = route {
        return host_ops_routes::handle(&app, route, &ctx, body, &peer, &snapshot).await;
    }
    // Orchestration / unattended: same host-port shape; it decides the session
    // guard (both envelopes) itself.
    if let Route::Orchestration(route) = route {
        return orchestration_routes::handle(&app, route, &ctx, body, &peer, &snapshot).await;
    }
    if let Route::CrossMachine(route) = route {
        return cross_machine_dispatch::handle(&app, route, &ctx, body, &peer).await;
    }
    // Release assets / iOS OTA / chat history: the OTA fetchers cannot log in, so
    // this cluster decides gate-or-not itself from the shared HTTP-entry rule.
    if let Route::ReleaseHistory(route) = route {
        return release_history_routes::handle(&app, route, &ctx, body, &peer, &snapshot).await;
    }
    // Server core: `/healthz` and `/readyz` are public (the shared HTTP-entry
    // exemption); `/metrics` and `/api/repo-operations` keep the ordinary gate.
    // The cluster runs the peer allowlist itself for every path.
    if let Route::ServerCore(route) = route {
        return server_core::handle(&app, route, &ctx, &peer, &snapshot).await;
    }
    // Temp artifacts: `/artifacts/<id>` is a capability path the Node gate
    // lets through (`http_entry::public_path`), so this cluster runs the peer
    // check itself and skips the ordinary gate only for those public shapes.
    if let Route::Artifacts = route {
        if artifacts::is_publish(&ctx.method, &ctx.path) {
            return artifacts::publish(&app, &ctx, &peer, &snapshot, body).await;
        }
        return artifacts::handle(
            &app,
            &ctx,
            &peer,
            &snapshot,
            parts.extensions.get::<artifacts::Resolved>(),
        )
        .await;
    }
    // Plugin UI files: Node's auth gate lets a static-extension path through
    // without a login (`http_entry::public_path`), so this route runs the peer
    // allowlist itself and decides the login gate from that shared rule. The
    // recheck pair stays behind the ordinary gate below.
    if let Route::Plugins(route) = route {
        if plugins::is_file_route(route) {
            return plugins::handle_file(&app, route, &ctx, &peer, &snapshot).await;
        }
    }
    // `public/` static files and the `.apk`/`.ipa` guard: Node's auth gate lets
    // a static-extension path through without a login (`http_entry::public_path`),
    // which is what lets the iOS OTA installer (no cookie) fetch
    // `/multicc-ios.ipa` after the manifest. Same admission order as the plugin
    // files: the peer allowlist first, then the login only for non-public paths.
    let static_public = if matches!(route, Route::StaticWebRoot | Route::StaticAssets(_)) {
        match plugins::file_admission(
            app.lan_only,
            http_gate::is_private_network_address(&peer),
            plugins::file_is_public(ctx.method.as_str(), &ctx.path),
        ) {
            plugins::FileAdmission::PeerRejected => {
                return express::json(
                    &ctx,
                    403,
                    &http_gate::public_peer_rejected_dto(&ctx.ids),
                    &[],
                );
            }
            plugins::FileAdmission::Public => true,
            plugins::FileAdmission::Gated => false,
        }
    } else {
        false
    };
    if !static_public {
        if let Some(refusal) = app.gate(&ctx, &peer, &snapshot).await {
            return refusal;
        }
    }
    // `/api/remote-screen`: the handler reads the raw body itself (it runs
    // `express.json` inside, before its method check), so it runs in front of
    // the global parser exactly like `Route::Upload`.
    if let Route::RemoteScreen = route {
        let Some(screen) = app.remote_screen.get() else {
            return express::error(&ctx, 503, "remote screen unavailable");
        };
        return screen.handle(&ctx, body).await;
    }
    // multer owns the raw multipart body: the upload route runs in front of the
    // global `express.json` (it applies that step itself for JSON bodies, which
    // is where the retired stack parsed them).
    if let Route::Upload = route {
        return file_transfer::upload(&ctx, body).await;
    }
    // CLI switching runs its own `publicSessionAccessGuard` before parsing the
    // body, exactly like the retired `app.use('/api/sessions/:id')` layer that
    // sat in front of the global `express.json`.
    if let Route::CliSwitch(route) = route {
        return cli_switch::handle_native(&app, route, &ctx, body).await;
    }
    if let Route::TurnExplain(route) = route {
        return turn_explain::handle(&app, route, &ctx, body).await;
    }
    // The ticket route sits in front of the global `express.json` with its
    // own `express.json({ limit: '4kb' })`; everything else gets the global one.
    let limit = match route {
        Route::DownloadTicket => 4 * 1024,
        _ => express::JSON_LIMIT,
    };
    let body = match express::json_body(&ctx, body, limit).await {
        Ok(value) => value,
        Err(error) => return express::error(&ctx, error.status, error.reason),
    };
    match route {
        Route::StaticAssets(route) => return static_assets_routes::handle(route, &ctx),
        // The retired `express.static(public/)` mount and the versioned-HTML
        // middleware in front of it, both resolved before the claim.
        Route::StaticWebRoot => {
            return static_web_root::handle(
                &app,
                &ctx,
                parts.extensions.get::<static_web_root::Resolved>(),
            )
            .await
        }
        Route::StandaloneCron(read) => {
            let Ok(records) = app.session_records() else {
                return express::error(&ctx, 503, "Session records unavailable");
            };
            return cron_list::handle(&app, &records, &ctx, read, body).await;
        }
        Route::CliTools(route) => {
            return cli_tools_native::handle_with_state(&app, &app.cli_tools, route, &ctx, &body)
                .await;
        }
        Route::ImChannel(route) => {
            return resident_channels::im::handle(&app, route, &ctx, &body).await;
        }
        Route::Plugins(route) => return plugins::handle(&app, route, &ctx, &body, &peer).await,
        Route::Employees(route) => return employees::handle(&app, route, &ctx, &body).await,
        Route::AutoOptions => return auto_options(&app, &ctx).await,
        Route::ModelCatalogOptions(_)
        | Route::ProviderModelsOptions
        | Route::CodexModelsOptions => return options(&ctx, "GET,HEAD"),
        Route::CodexModelsSyncOptions => return options(&ctx, "POST"),
        Route::ModelCatalogGet(catalog) => {
            return model_catalogs::catalog(&app, catalog, &ctx).await;
        }
        Route::ProviderModelsGet => return model_catalogs::provider_native(&app, &ctx).await,
        Route::CodexModelsGet | Route::CodexModelsSync => {
            let sync = matches!(route, Route::CodexModelsSync);
            return model_catalogs::codex_native(&app, &ctx, &body, sync).await;
        }
        Route::AgentResourcesOptionsGet => return options(&ctx, "GET,HEAD"),
        Route::AgentResourcesOptionsDelete => return options(&ctx, "DELETE"),
        Route::AgentResourcesOptionsShared => return options(&ctx, "GET,HEAD,DELETE"),
        route @ (Route::AgentResourcesSkills
        | Route::AgentPresets
        | Route::AgentPreset
        | Route::AgentClaudeSessions
        | Route::AgentClaudeSessionDelete
        | Route::AgentClaudeSessionsPurge) => {
            let records = app.session_records();
            return agent_resources::handle_local(&app, &ctx, route, move |operation| {
                records?.read(|tables| {
                    let rows: Vec<_> = tables
                        .sessions
                        .values()
                        .map(multicc_core::js::to_serde)
                        .collect();
                    operation(&rows)
                })?
            })
            .await;
        }
        Route::SecretsOptionsCollection => return options(&ctx, "GET,HEAD,POST"),
        Route::SecretsOptionsRename => return options(&ctx, "POST"),
        Route::SecretsOptionsItem => return options(&ctx, "DELETE"),
        Route::SecretsOptionsValue => return options(&ctx, "GET,HEAD"),
        Route::SecretsList => return secrets_vault::list(&app, &ctx).await,
        Route::SecretsCreate => return secrets_vault::create(&app, &ctx, &body).await,
        Route::SecretsRename => return secrets_vault::rename(&app, &ctx, &body).await,
        Route::SecretsDelete => return secrets_vault::remove(&app, &ctx).await,
        Route::SecretsReveal => return secrets_vault::reveal(&app, &ctx).await,
        Route::Skydive(route) => return skydive_routes::handle(&app, route, &ctx, &body).await,
        Route::GitAuth(route) => return git_auth::handle(&app, route, &ctx, &body).await,
        Route::PresetsOptions | Route::SmartRulesOptions | Route::QuotaGuardOptions => {
            return options(&ctx, "GET,HEAD,PUT");
        }
        Route::IntelligenceCatalogOptions => return options(&ctx, "GET,HEAD"),
        Route::IntelligenceCatalogRefreshOptions => return options(&ctx, "POST"),
        Route::IntelligenceCatalogOverridesOptions => return options(&ctx, "PUT"),
        Route::RouteHealthOptions => return options(&ctx, "GET,HEAD"),
        Route::RouteHealthClearOptions => return options(&ctx, "POST"),
        Route::PresetsMergeOptions | Route::DownloadTicketOptions => return options(&ctx, "POST"),
        Route::SubagentDefaultsOptions => return options(&ctx, "GET,HEAD"),
        Route::SubagentDefaultsSyncOptions => return options(&ctx, "POST"),
        Route::ServerInfoGet => {
            return system::local_server_info(&app, &ctx, !snapshot.secret.is_empty()).await;
        }
        Route::VersionCheckGet => return system::version_check(&app, &ctx).await,
        Route::CodexProxyTraceGet => {
            return system::local_codex_proxy_trace(&ctx, &app.codex_proxy_trace);
        }
        Route::ScanHistoryGet => return scan::local_history(&ctx, &app.scan_history),
        Route::ScanStatusGet => return scan::local_status(&ctx, &app.scan_history),
        Route::ScanRunPost => return scan::local_run(&app, &ctx, &body).await,
        Route::ScanRunOptions => return options(&ctx, "POST"),
        Route::ServerInfoOptions
        | Route::VersionCheckOptions
        | Route::CodexProxyTraceOptions
        | Route::ScanHistoryOptions
        | Route::ScanStatusOptions => return options(&ctx, "GET,HEAD"),
        Route::DownloadOptions
        | Route::UploadStatsOptions
        | Route::ProviderLimitHistoryOptions
        | Route::ClaudeModelsOptions
        | Route::ClaudeSubscriptionOptions
        | Route::CodexSubscriptionOptions
        | Route::TokenUsageGlobalOptions => return options(&ctx, "GET,HEAD"),
        Route::TokenUsageByRoleOptions | Route::TokenUsageRelayOutOptions => {
            return options(&ctx, "GET,HEAD")
        }
        Route::HostReadOptions(route) => return options(&ctx, route.allow()),
        Route::TurnLedgerOptions(route) => return options(&ctx, route.allow()),
        Route::FilesOptions => return options(&ctx, file_transfer::Route::Files.allow()),
        Route::UploadOptions => return options(&ctx, file_transfer::Route::Upload.allow()),
        Route::UploadCleanupOptions => return options(&ctx, "DELETE"),
        Route::DownloadTicket => {
            let (status, value) = download::issue(&app, &body, now_ms());
            let extra: &[(&str, &str)] = if status == 200 {
                &[("Cache-Control", "no-store")]
            } else {
                &[]
            };
            return express::json(&ctx, status, &value, extra);
        }
        Route::Download => return download::download(&app, &ctx).await,
        // This route scans session transcripts; it must not hold the store
        // lock other read-modify-write routes share.
        Route::TokenUsageGlobalGet => {
            let worker = Arc::clone(&app);
            let original_url = ctx.original_url.clone();
            let answered = tokio::task::spawn_blocking(move || {
                let mut state = worker
                    .token_usage_global
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                token_usage_global::answer(&worker.home_dir, &original_url, now_ms, &mut state)
            })
            .await;
            return match answered {
                Ok((status, text)) => express::send(
                    &ctx,
                    status,
                    "application/json; charset=utf-8",
                    text.into_bytes(),
                    &[],
                ),
                Err(_) => express::error(&ctx, 500, "native route panicked"),
            };
        }
        Route::TokenUsageByRoleGet => {
            return token_usage_by_role::get_native(&app, &ctx).await;
        }
        Route::TokenUsageRelayOutGet => {
            return token_usage_relay_out::get_native(&app, &ctx).await;
        }
        Route::HostReadGet(sub) => {
            return match sub {
                host_read::Route::AccessToken => {
                    host_read::access_token(&ctx, &snapshot.secret, &peer)
                }
                host_read::Route::VapidKey => web_push::vapid(&ctx, &app.vapid_key).await,
                host_read::Route::PushHealth => web_push::health(&app, &ctx).await,
                host_read::Route::Notify => notification_reads::settings(&app, &ctx).await,
                route @ (host_read::Route::Funnel
                | host_read::Route::Ipv6
                | host_read::Route::Sakurafrp) => {
                    tunnel_settings::read_status(&app, &ctx, route).await
                }
                host_read::Route::Tunnel => tunnel_settings::settings(&app, &ctx).await,
                host_read::Route::Power => {
                    let local = http_gate::is_local_request(&peer, &ctx.headers);
                    match app.power.settings(local).await {
                        Ok(settings) => express::json(&ctx, 200, &settings, &[]),
                        Err(()) => express::error(&ctx, 500, "cannot read power settings"),
                    }
                }
                host_read::Route::Battery => {
                    express::json(&ctx, 200, &app.battery.read(&app.power).await, &[])
                }
                host_read::Route::SessionPolicyAudit => {
                    host_read::session_policy_audit(&app, &ctx).await
                }
            };
        }
        Route::TurnLedger(turn_ledger::Route::Ledger) => {
            return turn_ledger::native_ledger(&app, &ctx).await;
        }
        Route::TurnLedger(turn_ledger::Route::TrustGet | turn_ledger::Route::TrustPost) => {
            return turn_ledger::native_codex_trust_for_app(&app, &ctx).await;
        }
        Route::FilesGet => return file_transfer::files(&app, &ctx).await,
        Route::SubagentDefaultsGet => return subagent_defaults::get(&app, &ctx).await,
        Route::SubagentDefaultsSync => return subagent_defaults::sync(&app, &ctx, &body).await,
        Route::Providers(route) => return providers::handle(&app, route, &ctx, &body).await,
        Route::SessionGit(route) => return session_git::handle(&app, route, &ctx, &body).await,
        Route::TaskShell(route) => return task_shell::handle(&app, route, &ctx, &body).await,
        Route::SessionAdmin(route) => return session_admin::handle(&app, route, &ctx, &body).await,
        Route::SessionRoutes(route) => {
            return session_routes::handle(&app, route, &ctx, &body).await
        }
        Route::TaskRoutes(route) => return task_routes::handle(&app, route, &ctx, &body).await,
        Route::Push(route) => return push_routes::handle(&app, route, &ctx, &body).await,
        Route::Air(route) => return air_routes::handle(&app, route, &ctx, &body).await,
        Route::AgyAccounts(route) => return agy_accounts::handle(&app, &ctx, route, &body).await,
        Route::CodebuddyAccounts(route) => {
            return codebuddy_accounts::handle(&app, &ctx, route, &body).await
        }
        Route::SshTunnel(route) => {
            return ssh_tunnel::handle(&app, &ctx, route, &body, &peer).await
        }
        Route::Quota(route) => return quota_routes::handle(&app, route, &ctx, &body).await,
        Route::Account(route) => return account_routes::handle(&app, route, &ctx, &body).await,
        Route::Events(route) => return event_routes::handle(&app, route, &ctx, &body).await,
        Route::DocsMemory(route) => {
            return docs_memory_routes::handle(&app, route, &ctx, &body).await
        }
        Route::Directory(route) => {
            return directory_routes::handle(&app, route, &ctx, &body, |app, session, force| {
                Box::pin(session_routes::destroy_for_directory(app, session, force))
            })
            .await;
        }
        Route::ProviderBalance(route) => return provider_balance::handle(&app, route, &ctx).await,
        Route::AutoProviderRouting(route) => {
            return auto_provider_routing::handle(&app, route, &ctx, &body).await
        }
        Route::VoiceGateway(route) => return voice_gateway::handle(&app, route, &ctx, &body).await,
        Route::Voice(route) => return voice_routes::handle(&app, route, &ctx, &body).await,
        Route::VoiceRuntime(route) => return voice_runtime::handle(&app, route, &ctx, &body).await,
        Route::ClaudeSubscriptionGet => {
            return account_subscription::get(&app, "claude", &ctx).await
        }
        Route::CodexSubscriptionGet => return account_subscription::get(&app, "codex", &ctx).await,
        Route::IntelligenceCatalogGet => {
            let full = ctx.original_url.contains("models=1") || ctx.original_url.contains("full=1");
            let mut payload = crate::intelligence_catalog_update::status_payload(full);
            payload["taskEvalRules"] = crate::task_eval_rules_update::status_payload();
            payload["auxStatus"] = aux_transport::status_summary(&app.data_root);
            return express::json(&ctx, 200, &payload, &[]);
        }
        Route::IntelligenceCatalogRefreshPost => {
            let ((status, mut payload), (_, rules_payload)) = tokio::join!(
                crate::intelligence_catalog_update::refresh_now(&app),
                crate::task_eval_rules_update::refresh_now(&app),
            );
            payload["taskEvalRules"] = rules_payload;
            payload["auxStatus"] = aux_transport::status_summary(&app.data_root);
            return express::json(&ctx, status, &payload, &[]);
        }
        Route::IntelligenceCatalogOverridesPut => {
            let (status, payload) =
                crate::intelligence_catalog_update::save_overrides_request(&app, &body);
            return express::json(&ctx, status, &payload, &[]);
        }
        Route::RouteHealthGet => {
            let root = app.data_root.clone();
            let snap = tokio::task::spawn_blocking(move || {
                let now = multicc_core::auth_runtime::now_ms();
                let mut payload = multicc_core::route_health::status_snapshot(Some(&root), now);
                payload["ok"] = serde_json::json!(true);
                payload
            })
            .await
            .unwrap_or_else(|_| serde_json::json!({"ok": false}));
            return express::json(&ctx, 200, &snap, &[]);
        }
        Route::RouteHealthClearPost => {
            let root = app.data_root.clone();
            let cli = body
                .get("cli")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let provider_id = body
                .get("providerId")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string);
            let snap = tokio::task::spawn_blocking(move || {
                let cleared = multicc_core::route_health::clear(
                    Some(&root),
                    cli.as_deref(),
                    provider_id.as_deref(),
                );
                let now = multicc_core::auth_runtime::now_ms();
                let mut payload = multicc_core::route_health::status_snapshot(Some(&root), now);
                payload["ok"] = serde_json::json!(true);
                payload["cleared"] = serde_json::json!(cleared);
                payload
            })
            .await
            .unwrap_or_else(|_| serde_json::json!({"ok": false}));
            return express::json(&ctx, 200, &snap, &[]);
        }
        _ => {}
    }
    let worker = Arc::clone(&app);
    let original_url = ctx.original_url.clone();
    let answered = tokio::task::spawn_blocking(move || {
        let _held = worker.store_lock.lock().unwrap_or_else(|e| e.into_inner());
        let root = &worker.data_root;
        if route == Route::ProviderLimitHistoryGet {
            let mut state = worker
                .provider_limit_history
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let value = provider_limit_history::get(
                root,
                &worker.home_dir,
                &original_url,
                now_ms(),
                &mut state,
            );
            return (200, multicc_core::js::serde::js_json_stringify(&value));
        }
        if route == Route::ClaudeModelsGet {
            let mut state = worker
                .claude_models
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let value = claude_models::get(
                root,
                &worker.package_root,
                &worker.home_dir,
                &original_url,
                now_ms,
                &mut state,
            );
            return (200, multicc_core::js::serde::js_json_stringify(&value));
        }
        // Keep this route's saved JSON lossless: unknown fields can contain
        // UTF-16 surrogates which serde_json::Value cannot represent.
        if matches!(route, Route::QuotaGuardGet | Route::QuotaGuardPut) {
            let (status, value) = match route {
                Route::QuotaGuardGet => quota_guard::get(root),
                _ => quota_guard::put(root, &body),
            };
            return (status, multicc_core::js::json_stringify(&value).unwrap());
        }
        let (status, value) = match route {
            Route::PresetsGet => run_config_presets::get(root),
            Route::PresetsPut => run_config_presets::put(root, &body),
            Route::PresetsMerge => run_config_presets::merge(root, &body),
            Route::SmartRulesGet => run_config_presets::get_smart_rules(root),
            Route::SmartRulesPut => run_config_presets::put_smart_rules(root, &body),
            Route::UploadStats => uploads::stats(),
            Route::UploadCleanup => uploads::cleanup(),
            _ => unreachable!("answered above"),
        };
        (status, multicc_core::js::serde::js_json_stringify(&value))
    })
    .await;
    match answered {
        Ok((status, text)) => {
            // The Node route set this before its availability check, so 304s
            // carry it too.
            let extra: &[(&str, &str)] = if matches!(
                route,
                Route::ProviderLimitHistoryGet | Route::SmartRulesGet | Route::SmartRulesPut
            ) {
                &[("Cache-Control", "no-store")]
            } else {
                &[]
            };
            express::send(
                &ctx,
                status,
                "application/json; charset=utf-8",
                text.into_bytes(),
                extra,
            )
        }
        Err(_) => express::error(&ctx, 500, "native route panicked"),
    }
}
