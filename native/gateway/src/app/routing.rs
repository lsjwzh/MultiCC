//! Route enum, Express-compatible `OPTIONS` union table, and path claim matcher.

use axum::http::Method;

use super::*;

/// A native route, matched the way Express matched the Node one:
/// case-insensitive, one optional trailing slash, raw (undecoded) path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Express's automatic OPTIONS for a path whose routes live in more than
    /// one cluster: the `Allow` list is the registration-order union of every
    /// cluster's share. A single-cluster path keeps its own cluster's
    /// responder (same answer, same error messages on host failure).
    AutoOptions,
    StandaloneCron(cron_list::Read),
    Auth(auth::Route),
    Services(services::Route),
    ExternalWorkspaces(external_workspaces::Route),
    SourceWorkspaces(source_workspaces::Route),
    QuotaGuardGet,
    QuotaGuardPut,
    QuotaGuardOptions,
    ProviderLimitHistoryGet,
    ProviderLimitHistoryOptions,
    ClaudeModelsGet,
    ClaudeModelsOptions,
    ClaudeSubscriptionGet,
    ClaudeSubscriptionOptions,
    CodexSubscriptionGet,
    CodexSubscriptionOptions,
    PresetsGet,
    PresetsPut,
    PresetsOptions,
    PresetsMerge,
    PresetsMergeOptions,
    SmartRulesGet,
    SmartRulesPut,
    SmartRulesOptions,
    IntelligenceCatalogGet,
    IntelligenceCatalogOptions,
    IntelligenceCatalogRefreshPost,
    IntelligenceCatalogRefreshOptions,
    IntelligenceCatalogOverridesPut,
    IntelligenceCatalogOverridesOptions,
    RouteHealthGet,
    RouteHealthOptions,
    RouteHealthClearPost,
    RouteHealthClearOptions,
    DownloadTicket,
    DownloadTicketOptions,
    Download,
    DownloadOptions,
    UploadStats,
    UploadStatsOptions,
    UploadCleanup,
    UploadCleanupOptions,
    TokenUsageGlobalGet,
    TokenUsageGlobalOptions,
    TokenUsageByRoleGet,
    TokenUsageByRoleOptions,
    TokenUsageRelayOutGet,
    TokenUsageRelayOutOptions,
    SubagentDefaultsGet,
    SubagentDefaultsOptions,
    SubagentDefaultsSync,
    SubagentDefaultsSyncOptions,
    ServerInfoGet,
    ServerInfoOptions,
    VersionCheckGet,
    VersionCheckOptions,
    CodexProxyTraceGet,
    CodexProxyTraceOptions,
    ScanHistoryGet,
    ScanHistoryOptions,
    ScanStatusGet,
    ScanStatusOptions,
    ScanRunPost,
    ScanRunOptions,
    ModelCatalogGet(model_catalogs::Catalog),
    ModelCatalogOptions(model_catalogs::Catalog),
    ProviderModelsGet,
    ProviderModelsOptions,
    CodexModelsGet,
    CodexModelsOptions,
    CodexModelsSync,
    CodexModelsSyncOptions,
    AgentResourcesSkills,
    AgentPresets,
    AgentPreset,
    AgentClaudeSessions,
    AgentClaudeSessionDelete,
    AgentClaudeSessionsPurge,
    AgentResourcesOptionsGet,
    AgentResourcesOptionsDelete,
    /// `/api/agent-resources/claude-sessions` registers both a GET and a
    /// DELETE route, so Express answers OPTIONS with both.
    AgentResourcesOptionsShared,
    SecretsList,
    SecretsCreate,
    SecretsRename,
    SecretsDelete,
    SecretsReveal,
    /// `/api/secrets` registers GET and POST.
    SecretsOptionsCollection,
    SecretsOptionsRename,
    SecretsOptionsItem,
    SecretsOptionsValue,
    GitAuth(git_auth::Route),
    HostReadGet(host_read::Route),
    HostReadOptions(host_read::Route),
    HostOps(host_ops_routes::Route),
    Orchestration(orchestration_routes::Route),
    CrossMachine(cross_machine_dispatch::Route),
    ReleaseHistory(release_history_routes::Route),
    StaticAssets(static_assets_routes::Route),
    /// The `public/` static web root. The filesystem resolution happens in
    /// `static_web_root::claim` and travels as a [`static_web_root::Resolved`]
    /// request extension, so this variant carries no payload.
    StaticWebRoot,
    /// The dual-root `/artifacts` static mount. Like [`Route::StaticWebRoot`],
    /// the resolution happens in `artifacts::claim` and travels as an
    /// [`artifacts::Resolved`] request extension.
    Artifacts,
    ServerCore(server_core::Route),
    Plugins(plugins::Route),
    ImChannel(resident_channels::im::Route),
    Employees(employees::Route),
    FilesGet,
    FilesOptions,
    Upload,
    UploadOptions,
    /// `/api/remote-screen` and everything below it. Node mounted it with
    /// `app.use`, so the whole prefix is one handler for every method (a
    /// non-GET/HEAD/POST method, OPTIONS included, is the handler's own 405,
    /// not Express's automatic answer).
    RemoteScreen,
    TurnLedger(turn_ledger::Route),
    TurnLedgerOptions(turn_ledger::Route),
    Providers(providers::Route),
    SessionGit(session_git::Route),
    TaskShell(task_shell::Route),
    SessionAdmin(session_admin::Route),
    SessionRoutes(session_routes::Route),
    CliSwitch(cli_switch::Route),
    TurnExplain(turn_explain::Route),
    ShareMachine(share_machine_routes::Route),
    TaskRoutes(task_routes::Route),
    Push(push_routes::Route),
    Air(air_routes::Route),
    Quota(quota_routes::Route),
    AgyAccounts(agy_accounts::Route),
    CodebuddyAccounts(codebuddy_accounts::Route),
    SshTunnel(ssh_tunnel::Route),
    Account(account_routes::Route),
    Events(event_routes::Route),
    DocsMemory(docs_memory_routes::Route),
    Directory(directory_routes::Route),
    ProviderBalance(provider_balance::Route),
    ProviderRelay(provider_relay::Route),
    AgyRelayPing,
    AgyRelayQuota,
    AgyRelayModels,
    ClaudeCliRelayPing,
    CodexCliRelayPing,
    AutoProviderRouting(auto_provider_routing::Route),
    VoiceGateway(voice_gateway::Route),
    Voice(voice_routes::Route),
    VoiceRuntime(voice_runtime::Route),
    CliTools(cli_tools_native::Route),
    Skydive(skydive_routes::Route),
}

/// Every cluster whose routes can share one path with another cluster, in the
/// order `server.js` registered the retired Express routes. A source returns
/// only the methods *that* cluster registers on the path: Express's automatic
/// OPTIONS answer is `appendMethods` over every matching layer in registration
/// order, so the first match must not answer alone.
///
/// Clusters whose paths never overlap another cluster's stay out of this list;
/// their own `claim` already unions their internal layers.
static OPTIONS_SOURCES: &[fn(&str) -> Option<String>] = &[
    // `/api/settings/{notify,tunnel,access-token,power}` and
    // `/api/tunnel/funnel`: host-read's GET/HEAD, registered before the
    // host-write POST. `/api/settings/task-attribution`: the host-write POST,
    // registered before the task-surface GET (the task-routes source below),
    // so the host-ops source must stay ahead of it.
    host_read::options_share,
    host_ops_routes::options_share,
    // `/api/sessions/:id`: session-admin's GET/HEAD then session-create/
    // profile/bundle/lifecycle; `/api/directories/:id/sessions`: session-admin
    // then session-create.
    session_admin_share,
    session_routes::options_share,
    // `POST /api/air/tasks/mark-achieved` registered before Air's
    // `GET /api/air/tasks/:id`.
    task_routes::options_share,
    air_routes::options_share,
    // `/api/providers/:id/models` (model catalogs, registered by the retired
    // server.js first) and `PATCH|DELETE /api/providers/:appType/:id`
    // (providers management).
    model_catalogs::options_share,
    providers::options_share,
    task_shell::options_share,
    quota_routes::options_share,
    agy_accounts::options_share,
    codebuddy_accounts::options_share,
    ssh_tunnel::options_share,
    account_routes::options_share,
    event_routes::options_share,
    docs_memory_routes::options_share,
    directory_routes::options_share,
    push_routes::options_share,
    share_machine_routes::options_share,
    // Orchestration / unattended: no path is shared with another cluster today
    // (the measured unions are single-source), but the cluster registers its
    // own multi-method paths here so a future overlap unions instead of
    // shadowing.
    orchestration_routes::options_share,
    cross_machine_dispatch::options_share,
    release_history_routes::options_share,
    // Release assets, iOS OTA and chat history: every path is single-source
    // today (measured), registered so a future overlap unions.
];

/// session-admin's share is paired with its guard segment for its own
/// responder; the union only needs the method list.
fn session_admin_share(path: &str) -> Option<String> {
    session_admin::options_share(path).map(|(allow, _)| allow.to_string())
}

/// The whole-app `Allow` for `path` when several clusters registered routes on
/// it; `None` when at most one cluster did (that cluster's own responder is
/// already exact, including its guard probe and host-failure message).
pub(super) fn options_allow(path: &str) -> Option<String> {
    let shares: Vec<String> = OPTIONS_SOURCES
        .iter()
        .filter_map(|source| source(path))
        .collect();
    if shares.len() < 2 {
        return None;
    }
    Some(multicc_core::route_options::merge(
        shares.iter().map(String::as_str),
    ))
}

/// Segment view of `/api/<rest>`, one optional trailing slash removed. Same
/// shape rule as every cluster's matcher.
pub(super) fn path_segments(path: &str) -> Option<Vec<&str>> {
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

/// The `:id` segment of `publicSessionAccessGuard`'s two `app.use` mounts
/// (`/api/sessions/:id`, `/api/v1/sessions/:id`), which run before the
/// automatic OPTIONS answer.
pub(super) fn guard_segment(path: &str) -> Option<usize> {
    let parts = path_segments(path)?;
    if parts[0].eq_ignore_ascii_case("sessions") && parts.len() >= 2 {
        Some(1)
    } else if parts.len() >= 3
        && parts[0].eq_ignore_ascii_case("v1")
        && parts[1].eq_ignore_ascii_case("sessions")
    {
        Some(2)
    } else {
        None
    }
}

pub(super) fn is_v1_path(path: &str) -> bool {
    path_segments(path)
        .and_then(|parts| parts.first().copied())
        .is_some_and(|head| head.eq_ignore_ascii_case("v1"))
}

/// `claim` plus the one route whose claim needs the query string: `GET|HEAD /`
/// is claimed only when it redirects (`?id=`/`?newid=`/`?cwd=` is the
/// terminal-session chain, which Express passed on to the HTML middleware).
pub fn claim_uri(method: &Method, uri: &axum::http::Uri) -> Option<Route> {
    claim(method, uri.path())
        .or_else(|| release_history_routes::claim_uri(method, uri).map(Route::ReleaseHistory))
        .or_else(|| static_assets_routes::claim_uri(method, uri).map(Route::StaticAssets))
}

/// The routes this front door owns. Anything else (including other methods
/// on these paths, which Express would have passed on) goes to Node.
///
/// Only paths with the exact-case `/api/` prefix are claimed: Node's auth
/// gate and JSON gzip test `req.path.startsWith('/api/')` case-sensitively,
/// and a differently-cased prefix took other branches there.
pub fn claim(method: &Method, path: &str) -> Option<Route> {
    if method == Method::OPTIONS && options_allow(path).is_some() {
        return Some(Route::AutoOptions);
    }
    // `/api/remote-screen`: one `app.use` mount in Node, so every method under
    // the prefix belongs to its handler. It is not in `OPTIONS_SOURCES`
    // (`app.use` produced no automatic OPTIONS) and its prefix is disjoint from
    // every cluster below, so claiming it first can neither shadow another
    // route nor be shadowed by one.
    if remote_screen::claims(path) {
        return Some(Route::RemoteScreen);
    }
    // The server-core literals `/healthz`, `/readyz`, `/metrics` and
    // `/api/repo-operations/:operationId`. None overlaps another cluster, so
    // the cluster answers its own OPTIONS; they are exact/single-segment
    // matchers and can be claimed up front.
    if let Some(route) = server_core::claim(method, path) {
        return Some(Route::ServerCore(route));
    }
    if let Some(route) = source_workspaces::claim(method, path) {
        return Some(Route::SourceWorkspaces(route));
    }
    if let Some(route) = external_workspaces::claim(method, path) {
        return Some(Route::ExternalWorkspaces(route));
    }
    if let Some(route) = services::claim(path) {
        return Some(Route::Services(route));
    }
    if artifacts::is_publish(method, path) {
        return Some(Route::Artifacts);
    }
    if let Some(route) = auth::claim(method, path) {
        return Some(Route::Auth(route));
    }
    if let Some(route) = model_catalogs::claim(method, path) {
        use model_catalogs::Route as Models;
        return Some(match route {
            Models::CatalogGet(catalog) => Route::ModelCatalogGet(catalog),
            Models::CatalogOptions(catalog) => Route::ModelCatalogOptions(catalog),
            Models::ProviderModelsGet => Route::ProviderModelsGet,
            Models::ProviderModelsOptions => Route::ProviderModelsOptions,
            Models::CodexModelsGet => Route::CodexModelsGet,
            Models::CodexModelsOptions => Route::CodexModelsOptions,
            Models::CodexModelsSync => Route::CodexModelsSync,
            Models::CodexModelsSyncOptions => Route::CodexModelsSyncOptions,
        });
    }
    if let Some(route) = agent_resources::claim(method, path) {
        return Some(route);
    }
    if let Some(route) = secrets_vault::claim(method, path) {
        return Some(route);
    }
    if let Some(claim) = turn_ledger::claim(method, path) {
        return Some(match claim {
            turn_ledger::Claim::Handle(route) => Route::TurnLedger(route),
            turn_ledger::Claim::Options(route) => Route::TurnLedgerOptions(route),
        });
    }
    if let Some(route) = provider_balance::claim(method, path) {
        return Some(Route::ProviderBalance(route));
    }
    if let Some(route) = provider_relay::claim(method, path) {
        return Some(Route::ProviderRelay(route));
    }
    if matches!(*method, Method::GET | Method::HEAD) && crate::ws_agy_relay::claims_ping(path) {
        return Some(Route::AgyRelayPing);
    }
    if matches!(*method, Method::GET | Method::HEAD) && crate::ws_agy_relay::claims_quota(path) {
        return Some(Route::AgyRelayQuota);
    }
    if matches!(*method, Method::GET | Method::HEAD) && crate::ws_agy_relay::claims_models(path) {
        return Some(Route::AgyRelayModels);
    }
    if matches!(*method, Method::GET | Method::HEAD) && crate::ws_claude_relay::claims_ping(path) {
        return Some(Route::ClaudeCliRelayPing);
    }
    if matches!(*method, Method::GET | Method::HEAD) && crate::ws_codex_relay::claims_ping(path) {
        return Some(Route::CodexCliRelayPing);
    }
    if let Some(route) = git_auth::claim(method, path) {
        return Some(Route::GitAuth(route));
    }
    if let Some(route) = session_git::claim(method, path) {
        return Some(Route::SessionGit(route));
    }
    if let Some(route) = task_shell::claim(method, path) {
        return Some(Route::TaskShell(route));
    }
    if let Some(route) = session_admin::claim(method, path) {
        return Some(Route::SessionAdmin(route));
    }
    // After session-admin: it keeps `GET /api/sessions/:id` and the shared
    // `OPTIONS` unions (which already include this cluster's `PATCH`/`DELETE`
    // and the `/api/directories/:id/sessions` `POST`). This cluster claims the
    // write half and its own literals; directory-routes is disjoint.
    if let Some(route) = session_routes::claim(method, path) {
        return Some(Route::SessionRoutes(route));
    }
    // Cross-CLI switching: one literal under the session guard
    // (`POST /api/sessions/:id/switch-cli`), disjoint from the other clusters.
    if let Some(route) = cli_switch::claim(method, path) {
        return Some(Route::CliSwitch(route));
    }
    if let Some(route) = turn_explain::claim(method, path) {
        return Some(Route::TurnExplain(route));
    }
    // Before Air: `POST /api/air/tasks/mark-achieved` is a literal this cluster
    // owns, while Air keeps `GET /api/air/tasks/:id`. Express registered the
    // POST first, so the shared path's OPTIONS union starts with POST.
    if let Some(route) = task_routes::claim(method, path) {
        return Some(Route::TaskRoutes(route));
    }
    if let Some(route) = air_routes::claim(method, path) {
        return Some(Route::Air(route));
    }
    // Antigravity account switching owns its own `/api/agy/accounts*`; no path
    // overlaps another cluster.
    if let Some(route) = agy_accounts::claim(method, path) {
        return Some(Route::AgyAccounts(route));
    }
    if let Some(route) = codebuddy_accounts::claim(method, path) {
        return Some(Route::CodebuddyAccounts(route));
    }
    if let Some(route) = ssh_tunnel::claim(method, path) {
        return Some(Route::SshTunnel(route));
    }
    if let Some(route) = quota_routes::claim(method, path) {
        return Some(Route::Quota(route));
    }
    // The account / credential cluster owns its own `/api/{claude,codex}/accounts`,
    // `/api/{claude,codex}/oauth`, `/api/{zcode,kimi}/auth` (minus the two
    // forwarded `login` POSTs), `/api/cli-accounts` and
    // `/api/commandcode/auth` literals; none overlaps another cluster.
    if let Some(route) = account_routes::claim(method, path) {
        return Some(Route::Account(route));
    }
    // The sharing / machines / workspaces cluster owns `/api/machines*`,
    // `/api/sessions/:id/share*`, `/api/share/:token/*`, `/api/workspaces/*`
    // and the public `/share/:token` page. The first four are disjoint from
    // every other cluster; the session-share literals are distinct from
    // session-admin's and session-routes' (`share`, `shares`, `share-messages`,
    // `share/:token`), which own the rest of `/api/sessions/:id`.
    if let Some(route) = share_machine_routes::claim(method, path) {
        return Some(Route::ShareMachine(route));
    }
    if let Some(route) = cross_machine_dispatch::claim(method, path) {
        return Some(Route::CrossMachine(route));
    }
    if let Some(route) = event_routes::claim(method, path) {
        return Some(Route::Events(route));
    }
    if let Some(route) = docs_memory_routes::claim(method, path) {
        return Some(Route::DocsMemory(route));
    }
    if let Some(route) = directory_routes::claim(method, path) {
        return Some(Route::Directory(route));
    }
    if let Some(route) = providers::claim(method, path) {
        return Some(Route::Providers(route));
    }
    if let Some(route) = auto_provider_routing::claim(method, path) {
        return Some(Route::AutoProviderRouting(route));
    }
    if let Some(route) = voice_gateway::claim(method, path) {
        return Some(Route::VoiceGateway(route));
    }
    if let Some(route) = voice_routes::claim(method, path) {
        return Some(Route::Voice(route));
    }
    if let Some(route) = voice_runtime::claim(method, path) {
        return Some(Route::VoiceRuntime(route));
    }
    if let Some(route) = skydive_routes::claim(method, path) {
        return Some(Route::Skydive(route));
    }
    if let Some(claim) = file_transfer::claim(method, path) {
        return Some(match claim {
            file_transfer::Claim::Handle(route) => match route {
                file_transfer::Route::Files => Route::FilesGet,
                file_transfer::Route::Upload => Route::Upload,
            },
            file_transfer::Claim::Options(route) => match route {
                file_transfer::Route::Files => Route::FilesOptions,
                file_transfer::Route::Upload => Route::UploadOptions,
            },
        });
    }
    if let Some(route) = push_routes::claim(method, path) {
        return Some(Route::Push(route));
    }
    // The host-and-system operations cluster owns `/api/restart`,
    // `/api/desktop-shutdown`, `/api/update*`, `/api/system/{developer-tools,
    // disk-access,agent-permissions,agent-install,ops-env,ops-run,env-doctor}*`,
    // `/api/settings/{notify,tunnel,access-token,power*,task-attribution}`,
    // `/api/tunnel/{restart/:provider,sakurafrp/public-url,funnel}`,
    // `/api/skill-sync/*`, `/api/sessions/:id/doctor` and
    // `/api/doctor/runs/*`. Every literal is disjoint from the other clusters;
    // the shared OPTIONS paths are handled by `OPTIONS_SOURCES` above.
    if let Some(route) = host_ops_routes::claim(method, path) {
        return Some(Route::HostOps(route));
    }
    // The orchestration and unattended cluster owns the Aux and goal routes
    // (`/api/aux/*`, `/api/settings/goal`, `/api/goal/precheck`) and 13
    // session-scoped routes: aux-runs, unattended, scheduled messages, tasks,
    // dispatches, user-input dismiss, queue, queue/action and the **v1** waits
    // listing. The unprefixed `GET /api/sessions/:id/waits` and the other six
    // wait-injector / detached routes are deliberately not claimed.
    if let Some(route) = orchestration_routes::claim(method, path) {
        return Some(Route::Orchestration(route));
    }
    if let Some(route) = release_history_routes::claim(method, path) {
        return Some(Route::ReleaseHistory(route));
    }
    if let Some(claim) = host_read::claim(method, path) {
        return Some(match claim {
            host_read::Claim::Get(route) => Route::HostReadGet(route),
            host_read::Claim::Options(route) => Route::HostReadOptions(route),
        });
    }
    // The static-assets rules: the three redirect families and the global
    // `.apk`/`.ipa` guard (the query-dependent `/air` case lives in
    // `claim_uri`). Last among the path-prefix matchers, like the retired
    // `mountRoutes(app)` which sat after the earlier API routes; the guard is
    // still broad, so claiming it after every literal keeps another cluster's
    // path (if one ever ended in `.apk`) untouched.
    if let Some(route) = static_assets_routes::claim(method, path) {
        return Some(Route::StaticAssets(route));
    }
    // The plugin cluster (`src/routes/plugins.js`): the literal
    // `POST /api/channels/recheck` (registered by `mount(app)`, after the auth
    // gate) and `GET /plugins/:id/*` (registered after it in `server.js`). It
    // sits after the static-assets guard on purpose: Express registered the
    // global `.apk`/`.ipa` rule first, so a plugin file with that extension
    // keeps the guard's 404. `/plugins/:id/*` needs its second slash
    // (path-to-regexp), so `/plugins/x` stays unclaimed.
    if let Some(route) = plugins::claim(method, path) {
        return Some(Route::Plugins(route));
    }
    if let Some(route) = employees::claim(method, path) {
        return Some(Route::Employees(route));
    }
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest).to_ascii_lowercase();
    match (rest.as_str(), method.as_str()) {
        ("settings/quota-guard", "GET" | "HEAD") => Some(Route::QuotaGuardGet),
        ("settings/quota-guard", "PUT") => Some(Route::QuotaGuardPut),
        ("settings/quota-guard", "OPTIONS") => Some(Route::QuotaGuardOptions),
        ("providers/limit-history", "GET" | "HEAD") => Some(Route::ProviderLimitHistoryGet),
        ("providers/limit-history", "OPTIONS") => Some(Route::ProviderLimitHistoryOptions),
        ("claude/models", "GET" | "HEAD") => Some(Route::ClaudeModelsGet),
        ("claude/models", "OPTIONS") => Some(Route::ClaudeModelsOptions),
        ("claude/subscription", "GET" | "HEAD") => Some(Route::ClaudeSubscriptionGet),
        ("claude/subscription", "OPTIONS") => Some(Route::ClaudeSubscriptionOptions),
        ("codex/subscription", "GET" | "HEAD") => Some(Route::CodexSubscriptionGet),
        ("codex/subscription", "OPTIONS") => Some(Route::CodexSubscriptionOptions),
        ("run-config/presets", "GET" | "HEAD") => Some(Route::PresetsGet),
        ("run-config/presets", "PUT") => Some(Route::PresetsPut),
        ("run-config/presets", "OPTIONS") => Some(Route::PresetsOptions),
        ("run-config/presets/merge", "POST") => Some(Route::PresetsMerge),
        ("run-config/presets/merge", "OPTIONS") => Some(Route::PresetsMergeOptions),
        ("run-config/smart-rules", "GET" | "HEAD") => Some(Route::SmartRulesGet),
        ("run-config/smart-rules", "PUT") => Some(Route::SmartRulesPut),
        ("run-config/smart-rules", "OPTIONS") => Some(Route::SmartRulesOptions),
        ("intelligence-catalog", "GET" | "HEAD") => Some(Route::IntelligenceCatalogGet),
        ("intelligence-catalog", "OPTIONS") => Some(Route::IntelligenceCatalogOptions),
        ("intelligence-catalog/refresh", "POST") => Some(Route::IntelligenceCatalogRefreshPost),
        ("intelligence-catalog/refresh", "OPTIONS") => {
            Some(Route::IntelligenceCatalogRefreshOptions)
        }
        ("intelligence-catalog/overrides", "PUT") => Some(Route::IntelligenceCatalogOverridesPut),
        ("intelligence-catalog/overrides", "OPTIONS") => {
            Some(Route::IntelligenceCatalogOverridesOptions)
        }
        ("route-health", "GET" | "HEAD") => Some(Route::RouteHealthGet),
        ("route-health", "OPTIONS") => Some(Route::RouteHealthOptions),
        ("route-health/clear", "POST") => Some(Route::RouteHealthClearPost),
        ("route-health/clear", "OPTIONS") => Some(Route::RouteHealthClearOptions),
        ("auth/download-ticket", "POST") => Some(Route::DownloadTicket),
        ("auth/download-ticket", "OPTIONS") => Some(Route::DownloadTicketOptions),
        ("download", "GET" | "HEAD") => Some(Route::Download),
        ("download", "OPTIONS") => Some(Route::DownloadOptions),
        ("uploads/stats", "GET" | "HEAD") => Some(Route::UploadStats),
        ("uploads/stats", "OPTIONS") => Some(Route::UploadStatsOptions),
        ("uploads/cleanup", "DELETE") => Some(Route::UploadCleanup),
        ("uploads/cleanup", "OPTIONS") => Some(Route::UploadCleanupOptions),
        ("token-usage/global", "GET" | "HEAD") => Some(Route::TokenUsageGlobalGet),
        ("token-usage/global", "OPTIONS") => Some(Route::TokenUsageGlobalOptions),
        ("token-usage/by-role", "GET" | "HEAD") => Some(Route::TokenUsageByRoleGet),
        ("token-usage/by-role", "OPTIONS") => Some(Route::TokenUsageByRoleOptions),
        ("token-usage/relay-out", "GET" | "HEAD") => Some(Route::TokenUsageRelayOutGet),
        ("token-usage/relay-out", "OPTIONS") => Some(Route::TokenUsageRelayOutOptions),
        ("subagent-defaults", "GET" | "HEAD") => Some(Route::SubagentDefaultsGet),
        ("subagent-defaults", "OPTIONS") => Some(Route::SubagentDefaultsOptions),
        ("subagent-defaults/sync", "POST") => Some(Route::SubagentDefaultsSync),
        ("subagent-defaults/sync", "OPTIONS") => Some(Route::SubagentDefaultsSyncOptions),
        ("server-info", "GET" | "HEAD") => Some(Route::ServerInfoGet),
        ("server-info", "OPTIONS") => Some(Route::ServerInfoOptions),
        ("version-check", "GET" | "HEAD") => Some(Route::VersionCheckGet),
        ("version-check", "OPTIONS") => Some(Route::VersionCheckOptions),
        ("debug/codex-proxy-trace", "GET" | "HEAD") => Some(Route::CodexProxyTraceGet),
        ("debug/codex-proxy-trace", "OPTIONS") => Some(Route::CodexProxyTraceOptions),
        ("scan/history", "GET" | "HEAD") => Some(Route::ScanHistoryGet),
        ("scan/history", "OPTIONS") => Some(Route::ScanHistoryOptions),
        ("scan/status", "GET" | "HEAD") => Some(Route::ScanStatusGet),
        ("scan/status", "OPTIONS") => Some(Route::ScanStatusOptions),
        ("scan/run", "POST") => Some(Route::ScanRunPost),
        ("scan/run", "OPTIONS") => Some(Route::ScanRunOptions),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literal_paths_union_the_param_shape_methods() {
        // `/api/sessions/import` and `/api/sessions/import-zip` are matched both
        // by the `:id` shape (session-admin's GET/HEAD, session-profile's
        // PATCH, session-lifecycle's DELETE) and by the literal bundle POST.
        for path in ["/api/sessions/import", "/api/sessions/import-zip"] {
            assert_eq!(
                options_allow(path).as_deref(),
                Some("GET,HEAD,PATCH,POST,DELETE"),
                "{path}"
            );
            assert_eq!(claim(&Method::OPTIONS, path), Some(Route::AutoOptions));
        }
    }

    #[test]
    fn a_pure_param_path_keeps_its_whole_allow() {
        assert_eq!(
            options_allow("/api/sessions/s1").as_deref(),
            Some("GET,HEAD,PATCH,DELETE")
        );
        // One cluster only: its own responder already holds the exact answer
        // (and its own host-failure message), so the front door leaves it there.
        assert_eq!(options_allow("/api/sessions/s1/memory"), None);
        assert!(matches!(
            claim(&Method::OPTIONS, "/api/sessions/s1/memory"),
            Some(Route::SessionRoutes(_))
        ));
        assert_eq!(options_allow("/api/v1/sessions/s1"), None);
    }

    #[test]
    fn multi_cluster_contributions_keep_express_order() {
        // Task-routes' literal POST registered before Air's `:id` GET/HEAD.
        assert_eq!(
            options_allow("/api/air/tasks/mark-achieved").as_deref(),
            Some("POST,GET,HEAD")
        );
        // session-admin's GET/HEAD registered before session-create's POST.
        assert_eq!(
            options_allow("/api/directories/d1/sessions").as_deref(),
            Some("GET,HEAD,POST")
        );
        // Model catalogs' `GET /api/providers/:id/models` shares its
        // three-segment shape with providers' `PATCH|DELETE
        // /api/providers/:appType/:id`; the retired server.js mounted the GET
        // first (mountProviderModelRoutes before mountManagementRoutes).
        assert_eq!(
            options_allow("/api/providers/Main/models").as_deref(),
            Some("GET,HEAD,PATCH,DELETE")
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/Main/models"),
            Some(Route::AutoOptions)
        );
        // A provider management path has no catalog twin: its own responder
        // stays in charge.
        assert_eq!(options_allow("/api/providers/claude/claude-1"), None);
        assert_eq!(
            claim(&Method::OPTIONS, "/api/air/tasks/mark-achieved"),
            Some(Route::AutoOptions)
        );
    }

    #[test]
    fn unknown_paths_still_fall_through_to_node() {
        assert_eq!(options_allow("/api/not-a-route"), None);
        assert_eq!(claim(&Method::OPTIONS, "/api/not-a-route"), None);
        assert_eq!(claim(&Method::OPTIONS, "/api/nope/nothing"), None);
        assert_eq!(
            claim(&Method::OPTIONS, "/api/sessions"),
            Some(Route::SessionAdmin(session_admin::Route::Options {
                allow: "GET,HEAD",
                guard_segment: None
            }))
        );
        // The guard mount is a path shape, not a cluster: it never makes a
        // path the front door does not own into an answer.
        assert_eq!(guard_segment("/api/sessions/import"), Some(1));
        assert_eq!(guard_segment("/api/v1/sessions/s1"), Some(2));
        assert_eq!(guard_segment("/api/directories/d1/sessions"), None);
    }

    #[test]
    fn claims_follow_express_matching() {
        assert_eq!(
            claim(&Method::GET, "/api/Settings/Quota-Guard/"),
            Some(Route::QuotaGuardGet)
        );
        assert_eq!(
            claim(&Method::PUT, "/api/settings/quota-guard"),
            Some(Route::QuotaGuardPut)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/settings/quota-guard"),
            Some(Route::QuotaGuardOptions)
        );
        assert_eq!(claim(&Method::GET, "/API/settings/quota-guard"), None);
        assert_eq!(claim(&Method::GET, "/api/settings/quota-guard//"), None);
        assert_eq!(claim(&Method::POST, "/api/settings/quota-guard"), None);
        assert_eq!(
            claim(&Method::GET, "/api/providers/limit-history"),
            Some(Route::ProviderLimitHistoryGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Providers/Limit-History/"),
            Some(Route::ProviderLimitHistoryGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/providers/limit-history"),
            Some(Route::ProviderLimitHistoryOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/providers/limit-history"), None);
        assert_eq!(claim(&Method::GET, "/api/providers/limit-history//"), None);
        assert_eq!(claim(&Method::GET, "/API/providers/limit-history"), None);
        for (path, mixed, get, options) in [
            (
                "/api/claude/subscription",
                "/api/Claude/Subscription/",
                Route::ClaudeSubscriptionGet,
                Route::ClaudeSubscriptionOptions,
            ),
            (
                "/api/codex/subscription",
                "/api/Codex/Subscription/",
                Route::CodexSubscriptionGet,
                Route::CodexSubscriptionOptions,
            ),
        ] {
            assert_eq!(claim(&Method::GET, path), Some(get));
            assert_eq!(claim(&Method::HEAD, mixed), Some(get));
            assert_eq!(claim(&Method::OPTIONS, path), Some(options));
            assert_eq!(claim(&Method::OPTIONS, &format!("{path}/")), Some(options));
            assert_eq!(claim(&Method::POST, path), None);
            assert_eq!(claim(&Method::GET, &format!("{path}//")), None);
            assert_eq!(claim(&Method::GET, &path.replace("/api/", "/API/")), None);
        }
        assert_eq!(
            claim(&Method::GET, "/api/run-config/presets"),
            Some(Route::PresetsGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Run-Config/Presets/"),
            Some(Route::PresetsGet)
        );
        assert_eq!(
            claim(&Method::PUT, "/api/run-config/presets"),
            Some(Route::PresetsPut)
        );
        assert_eq!(
            claim(&Method::POST, "/api/run-config/presets/merge"),
            Some(Route::PresetsMerge)
        );
        assert_eq!(claim(&Method::POST, "/api/run-config/presets"), None);
        assert_eq!(claim(&Method::GET, "/api/run-config/presets//"), None);
        assert_eq!(claim(&Method::GET, "/API/run-config/presets"), None);
        assert_eq!(claim(&Method::GET, "/api/run%2Dconfig/presets"), None);
        let rules = "/api/run-config/smart-rules";
        assert_eq!(claim(&Method::GET, rules), Some(Route::SmartRulesGet));
        assert_eq!(claim(&Method::HEAD, rules), Some(Route::SmartRulesGet));
        assert_eq!(claim(&Method::PUT, rules), Some(Route::SmartRulesPut));
        assert_eq!(
            claim(&Method::OPTIONS, rules),
            Some(Route::SmartRulesOptions)
        );
        assert_eq!(claim(&Method::POST, rules), None);
        assert_eq!(
            claim(&Method::HEAD, "/api/Download/"),
            Some(Route::Download)
        );
        assert_eq!(claim(&Method::POST, "/api/download"), None);
        assert_eq!(
            claim(&Method::POST, "/api/auth/download-ticket"),
            Some(Route::DownloadTicket)
        );
        assert_eq!(claim(&Method::GET, "/api/auth/download-ticket"), None);
        assert_eq!(
            claim(&Method::DELETE, "/api/uploads/cleanup"),
            Some(Route::UploadCleanup)
        );
        assert_eq!(claim(&Method::GET, "/api/uploads/cleanup"), None);
        assert_eq!(
            claim(&Method::GET, "/api/token-usage/global"),
            Some(Route::TokenUsageGlobalGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Token-Usage/Global/"),
            Some(Route::TokenUsageGlobalGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/token-usage/global"),
            Some(Route::TokenUsageGlobalOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/token-usage/global"), None);
        assert_eq!(claim(&Method::GET, "/api/token-usage/global//"), None);
        assert_eq!(claim(&Method::GET, "/API/token-usage/global"), None);
        assert_eq!(
            claim(&Method::GET, "/api/token-usage/by-role"),
            Some(Route::TokenUsageByRoleGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Token-Usage/By-Role/"),
            Some(Route::TokenUsageByRoleGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/token-usage/by-role"),
            Some(Route::TokenUsageByRoleOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/token-usage/by-role"), None);
        assert_eq!(claim(&Method::GET, "/API/token-usage/by-role"), None);
        assert_eq!(claim(&Method::GET, "/api/token-usage/by-role/x"), None);
        assert_eq!(
            claim(&Method::GET, "/api/token-usage/relay-out"),
            Some(Route::TokenUsageRelayOutGet)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Token-Usage/Relay-Out/"),
            Some(Route::TokenUsageRelayOutGet)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/token-usage/relay-out"),
            Some(Route::TokenUsageRelayOutOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/token-usage/relay-out"), None);
        assert_eq!(claim(&Method::GET, "/API/token-usage/relay-out"), None);
        assert_eq!(claim(&Method::GET, "/api/token-usage/relay-out/x"), None);
        assert_eq!(claim(&Method::GET, "/api/token-usage"), None);
        assert_eq!(claim(&Method::GET, "/api/files"), Some(Route::FilesGet));
        assert_eq!(claim(&Method::HEAD, "/api/Files/"), Some(Route::FilesGet));
        assert_eq!(
            claim(&Method::OPTIONS, "/api/files"),
            Some(Route::FilesOptions)
        );
        assert_eq!(claim(&Method::POST, "/api/files"), None);
        assert_eq!(claim(&Method::GET, "/api/files//"), None);
        assert_eq!(claim(&Method::POST, "/api/upload"), Some(Route::Upload));
        assert_eq!(
            claim(&Method::OPTIONS, "/api/Upload/"),
            Some(Route::UploadOptions)
        );
        assert_eq!(claim(&Method::GET, "/api/upload"), None);
        assert_eq!(claim(&Method::HEAD, "/api/upload"), None);
        // `/api/remote-screen` is one `app.use` mount: the bare path and
        // everything below it, for every method (OPTIONS is the handler's own
        // 405, not an automatic answer, so it is not in the OPTIONS union).
        assert_eq!(
            claim(&Method::GET, "/api/remote-screen"),
            Some(Route::RemoteScreen)
        );
        assert_eq!(
            claim(&Method::POST, "/api/remote-screen/capabilities"),
            Some(Route::RemoteScreen)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/remote-screen/frame/1"),
            Some(Route::RemoteScreen)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/remote-screen"),
            Some(Route::RemoteScreen)
        );
        assert_eq!(options_allow("/api/remote-screen"), None);
        assert_eq!(claim(&Method::GET, "/api/remote-screenx"), None);
        assert_eq!(claim(&Method::GET, "/API/REMOTE-SCREEN"), None);
        assert_eq!(claim(&Method::GET, "/api"), None);
        for (path, mixed, get) in [
            (
                "/api/server-info",
                "/api/Server-Info/",
                Route::ServerInfoGet,
            ),
            (
                "/api/version-check",
                "/api/Version-Check/",
                Route::VersionCheckGet,
            ),
            (
                "/api/debug/codex-proxy-trace",
                "/api/Debug/Codex-Proxy-Trace/",
                Route::CodexProxyTraceGet,
            ),
            (
                "/api/scan/history",
                "/api/Scan/History/",
                Route::ScanHistoryGet,
            ),
        ] {
            assert_eq!(claim(&Method::GET, path), Some(get));
            assert_eq!(claim(&Method::HEAD, mixed), Some(get));
            assert!(matches!(
                claim(&Method::OPTIONS, path),
                Some(Route::ServerInfoOptions)
                    | Some(Route::VersionCheckOptions)
                    | Some(Route::CodexProxyTraceOptions)
                    | Some(Route::ScanHistoryOptions)
            ));
            assert_eq!(claim(&Method::POST, path), None);
            assert_eq!(claim(&Method::GET, &format!("{path}//")), None);
            assert_eq!(claim(&Method::GET, &path.replace("/api/", "/API/")), None);
        }
        assert_eq!(claim(&Method::GET, "/api/debug"), None);
        assert_eq!(claim(&Method::GET, "/api/scan"), None);
    }

    #[test]
    fn model_catalog_claims_keep_the_express_shape() {
        use model_catalogs::Catalog;
        for (path, catalog) in [
            ("/api/opencode/models", Catalog::OpenCode),
            ("/api/Qoder/Models/", Catalog::Qoder),
            ("/api/grok/models", Catalog::Grok),
            ("/api/commandcode/models", Catalog::Commandcode),
            ("/api/codebuddy/models", Catalog::Codebuddy),
        ] {
            assert_eq!(
                claim(&Method::GET, path),
                Some(Route::ModelCatalogGet(catalog))
            );
            assert_eq!(
                claim(&Method::HEAD, path),
                Some(Route::ModelCatalogGet(catalog))
            );
            assert_eq!(
                claim(&Method::OPTIONS, path),
                Some(Route::ModelCatalogOptions(catalog))
            );
            assert_eq!(claim(&Method::POST, path), None);
            assert_eq!(claim(&Method::GET, &format!("{path}//")), None);
        }
        // The :id is one segment and keeps its case; the literal segments do
        // not.
        assert_eq!(
            claim(&Method::GET, "/api/Providers/Main/models"),
            Some(Route::ProviderModelsGet)
        );
        assert_eq!(
            model_catalogs::provider_id_from_path("/api/Providers/My%20Relay/models"),
            Some("My Relay".to_string())
        );
        assert_eq!(claim(&Method::GET, "/api/providers//models"), None);
        assert_eq!(claim(&Method::GET, "/api/providers/a/b/models"), None);
        assert_eq!(
            claim(&Method::GET, "/api/codex/models"),
            Some(Route::CodexModelsGet)
        );
        assert_eq!(
            claim(&Method::POST, "/api/codex/models/sync"),
            Some(Route::CodexModelsSync)
        );
        assert_eq!(claim(&Method::GET, "/api/codex/models/sync"), None);
        assert_eq!(claim(&Method::GET, "/api/opencode/models/extra"), None);
    }

    #[test]
    fn agent_resource_claims_keep_the_express_shape() {
        for (path, mixed, route) in [
            (
                "/api/agent-resources/skills",
                "/api/Agent-Resources/Skills/",
                Route::AgentResourcesSkills,
            ),
            (
                "/api/agent-presets",
                "/api/Agent-Presets/",
                Route::AgentPresets,
            ),
        ] {
            assert_eq!(claim(&Method::GET, path), Some(route));
            assert_eq!(claim(&Method::HEAD, mixed), Some(route));
            assert_eq!(
                claim(&Method::OPTIONS, path),
                Some(Route::AgentResourcesOptionsGet)
            );
            assert_eq!(claim(&Method::POST, path), None);
            assert_eq!(claim(&Method::DELETE, path), None);
            assert_eq!(claim(&Method::GET, &format!("{path}//")), None);
            assert_eq!(claim(&Method::GET, &path.replace("/api/", "/API/")), None);
        }
        // The :id is one non-empty segment, decoded, and keeps its case.
        assert_eq!(
            claim(&Method::GET, "/api/Agent-Presets/My%20Preset"),
            Some(Route::AgentPreset)
        );
        assert_eq!(
            agent_resources::preset_id_from_path("/api/agent-presets/My%20Preset"),
            Some("My Preset".to_string())
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/agent-presets/my-preset/"),
            Some(Route::AgentPreset)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/agent-presets/my-preset"),
            Some(Route::AgentResourcesOptionsGet)
        );
        assert_eq!(
            claim(&Method::GET, "/api/agent-presets"),
            Some(Route::AgentPresets)
        );
        assert_eq!(claim(&Method::GET, "/api/agent-presets/a/b"), None);

        // `/api/agent-resources/claude-sessions` registers GET and DELETE, so
        // OPTIONS collects both; the two-parameter path only has DELETE.
        assert_eq!(
            claim(&Method::GET, "/api/agent-resources/claude-sessions"),
            Some(Route::AgentClaudeSessions)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Agent-Resources/Claude-Sessions/"),
            Some(Route::AgentClaudeSessions)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/agent-resources/claude-sessions"),
            Some(Route::AgentClaudeSessionsPurge)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/agent-resources/claude-sessions"),
            Some(Route::AgentResourcesOptionsShared)
        );
        assert_eq!(
            claim(
                &Method::DELETE,
                "/api/agent-resources/claude-sessions/proj/abc"
            ),
            Some(Route::AgentClaudeSessionDelete)
        );
        assert_eq!(
            agent_resources::session_delete_params_from_path(
                "/api/agent-resources/claude-sessions/My%20Project/s%2Fid",
            ),
            Some(("My Project".to_string(), "s/id".to_string()))
        );
        assert_eq!(
            claim(
                &Method::OPTIONS,
                "/api/agent-resources/claude-sessions/proj/abc"
            ),
            Some(Route::AgentResourcesOptionsDelete)
        );
        assert_eq!(
            claim(
                &Method::GET,
                "/api/agent-resources/claude-sessions/proj/abc"
            ),
            None
        );
        // Exactly two extra segments.
        assert_eq!(
            claim(
                &Method::DELETE,
                "/api/agent-resources/claude-sessions/a/b/c"
            ),
            None
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/agent-resources/claude-sessions//abc"),
            None
        );
        assert_eq!(
            claim(
                &Method::DELETE,
                "/api/agent-resources/claude-sessions/proj/"
            ),
            None
        );
    }

    #[test]
    fn secrets_vault_claims_keep_the_express_shape() {
        // The literal segment is case-insensitive (Express default routing);
        // the parameter is not.
        assert_eq!(
            claim(&Method::GET, "/api/SECRETS"),
            Some(Route::SecretsList)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/Secrets/"),
            Some(Route::SecretsList)
        );
        assert_eq!(
            claim(&Method::POST, "/api/secrets"),
            Some(Route::SecretsCreate)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/Secrets"),
            Some(Route::SecretsOptionsCollection)
        );
        assert_eq!(claim(&Method::GET, "/API/secrets"), None);
        assert_eq!(claim(&Method::GET, "/api/secrets//"), None);
        assert_eq!(claim(&Method::PUT, "/api/secrets"), None);

        // One parameter segment; its case survives into the decoded name.
        assert_eq!(
            claim(&Method::DELETE, "/api/secrets/MiXeD"),
            Some(Route::SecretsDelete)
        );
        assert_eq!(
            secrets_vault::path_name("/api/Secrets/MiXeD/"),
            Some("MiXeD".to_string())
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/secrets/old"),
            Some(Route::SecretsOptionsItem)
        );
        assert_eq!(claim(&Method::GET, "/api/secrets/old"), None);
        // `rename` is an ordinary name for the DELETE route, and a trailing
        // slash is what strict routing off accepts.
        assert_eq!(
            claim(&Method::DELETE, "/api/secrets/rename"),
            Some(Route::SecretsDelete)
        );
        assert_eq!(
            claim(&Method::DELETE, "/api/secrets/old/"),
            Some(Route::SecretsDelete)
        );

        assert_eq!(
            claim(&Method::POST, "/api/secrets/old/rename"),
            Some(Route::SecretsRename)
        );
        assert_eq!(
            claim(&Method::POST, "/api/secrets/old/rename/"),
            Some(Route::SecretsRename)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/secrets/old/rename"),
            Some(Route::SecretsOptionsRename)
        );
        assert_eq!(claim(&Method::GET, "/api/secrets/old/rename"), None);

        assert_eq!(
            claim(&Method::GET, "/api/secrets/old/value"),
            Some(Route::SecretsReveal)
        );
        assert_eq!(
            claim(&Method::HEAD, "/api/secrets/old/value/"),
            Some(Route::SecretsReveal)
        );
        assert_eq!(
            claim(&Method::OPTIONS, "/api/secrets/old/value"),
            Some(Route::SecretsOptionsValue)
        );
        assert_eq!(claim(&Method::DELETE, "/api/secrets/old/value"), None);

        // Two segments with any other suffix, an empty segment and one slash
        // too many were not routes Express had.
        assert_eq!(claim(&Method::POST, "/api/secrets/old/other"), None);
        assert_eq!(claim(&Method::GET, "/api/secrets/old/value/extra"), None);
        assert_eq!(claim(&Method::DELETE, "/api/secrets//"), None);
        assert_eq!(claim(&Method::DELETE, "/api/secrets/old//"), None);
        // A different route family.
        assert_eq!(claim(&Method::GET, "/api/secret"), None);
        assert_eq!(claim(&Method::GET, "/api/secrets-tokens"), None);
    }
}
