//! Routes the front door answers itself instead of forwarding to Node.
//!
//! Each one replaced a Node route that was deleted in the same change, so it
//! keeps that route's whole contract: the auth gate in front of it
//! (`multicc_core::http_gate`), Express's response behavior ([`express`]),
//! and the route's own request/response shapes. docs/gateway.md §8 lists
//! them and the few documented differences.

pub mod accept;
pub mod account_routes;
pub mod account_subscription;
pub mod agent_resources;
mod agy_accounts;
pub(crate) use multicc_cli_relay::agy_catalog;
pub(crate) mod agy_quota;
pub mod air_routes;
pub mod artifacts;
pub mod auth;
pub mod auto_provider_routing;
mod aux_goal;
pub(crate) mod aux_runtime;
pub(crate) use multicc_cli_relay::aux_transport;
pub(crate) mod cdpd_provisioner;
pub mod claude_models;
pub mod cli_switch;
pub mod cli_tools_native;
mod codebuddy_accounts;
mod cron_calendar;
mod cron_create;
pub(crate) mod cron_list;
pub(crate) mod cron_runtime;
mod cron_script;
pub mod cross_machine_dispatch;
pub mod directory_list;
mod directory_routes;
pub mod docs_memory_routes;
pub mod download;
pub(crate) mod employee_skill_advisor;
pub mod employees;
pub(crate) mod event_engine;
pub mod event_routes;
pub mod express;
pub mod external_workspaces;
pub mod file_transfer;
pub mod git_auth;
mod host_battery;
mod host_doctor;
mod host_lifecycle;
pub mod host_ops_routes;
mod host_power;
pub mod host_read;
mod host_system;
pub mod ios_udid_native;
pub(crate) mod maintenance;
pub(crate) mod maintenance_extra;
pub(crate) mod memory_auto;
mod message_page;
pub mod message_search_worker;
pub mod model_catalogs;
mod notification_reads;
pub mod orchestration_routes;
pub mod plugins;
pub mod provider_balance;
mod provider_balance_adapters;
mod provider_balance_panels;
mod provider_catalog_stats;
pub mod provider_limit_history;
pub mod provider_relay;
mod provider_reset_cards;
pub mod providers;
pub mod push_routes;
pub mod quota_guard;
pub mod quota_routes;
pub mod relay_probe;
pub mod release_history_routes;
pub mod remote_annotation;
pub mod remote_screen;
mod repo_operations;
pub(crate) mod resident_channels;
pub mod run_config_presets;
pub(crate) mod runtime_security;
pub mod scan;
pub mod scoped_auth;
pub mod secrets_vault;
pub mod server_core;
mod service_transport;
pub mod services;
pub mod session_admin;
pub mod session_git;
pub(crate) mod session_merge;
pub mod session_routes;
pub mod share_entry;
mod share_machine_routes;
pub mod skill_sync_native;
pub mod skydive_routes;
pub mod turn_explain;
pub(crate) use share_machine_routes::{
    claim_proxy as claims_machine_proxy, handle_proxy as handle_machine_proxy,
};
pub mod smart_eval;
pub mod source_workspaces;
mod ssh_tunnel;
mod standalone_catalog;
pub(crate) mod standalone_events;
pub mod static_assets_routes;
pub mod static_web_root;
pub mod subagent_defaults;
pub mod system;
pub(crate) mod task_board_classify;
pub mod task_routes;
pub mod task_shell;
pub mod token_usage_by_role;
pub mod token_usage_global;
pub mod token_usage_relay_out;
pub(crate) mod trigger_scheduler;
pub mod tunnel_settings;
pub(crate) mod turn_classify;
pub mod turn_ledger;
pub(crate) mod unattended_runtime;
mod update_start;
mod update_status;
pub mod uploads;
pub mod voice_gateway;
pub mod voice_native;
pub mod voice_routes;
pub mod voice_runtime;
pub(crate) mod web2api;
pub(crate) mod web_push;
pub(crate) mod workspace_stream;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Body;
use axum::http::Response;
use multicc_core::download_ticket::DownloadTickets;
use multicc_core::http_gate::{self, GateDecision, GatePolicy, GateRequest};
use multicc_core::js::string::js_trim;
use multicc_core::network_policy::{env_enabled, NetworkPolicy};
use multicc_core::session_records::SessionRecords;

use crate::args::ServeOptions;
use express::RequestCtx;

fn user_home() -> PathBuf {
    select_user_home(
        cfg!(windows),
        std::env::var_os("USERPROFILE"),
        std::env::var_os("HOME"),
    )
}

fn select_user_home(
    windows: bool,
    profile: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    let nonempty = |value: &std::ffi::OsString| !value.is_empty();
    let profile = profile.filter(nonempty);
    let home = home.filter(nonempty);
    (if windows { profile.or(home) } else { home })
        .map(PathBuf::from)
        .unwrap_or_default()
}

mod dispatch;
mod routing;

pub(crate) use dispatch::auth_runtime_unavailable;
pub use dispatch::handle;
use dispatch::options;
pub use routing::{claim, claim_uri, Route};

pub struct App {
    /// Static assets ship beside the canonical server entry, not the data root.
    pub public_dir: PathBuf,
    /// `MULTICC_PATHS.root` (src/paths.js `resolveDataDir`).
    pub data_root: PathBuf,
    pub(crate) session_records: OnceLock<Arc<SessionRecords>>,
    pub services: std::sync::OnceLock<Arc<services::Runtime>>,
    pub external_workspaces:
        std::sync::OnceLock<Arc<multicc_core::workspace_sharing::external::Runtime>>,
    /// The front door's own `multicc-remote` supervisor. HTTP forwarding, the
    /// WS bridge and the annotation relay all share this one `Arc`: the process
    /// contract has a single owner of the child's stdin lifeline, so a
    /// per-surface supervisor would spawn a second child and split the loopback
    /// port/secret. `RemoteChild::new` does not spawn — the child starts on the
    /// first `ensure()`. Installed by `daemon::serve` for both `--node` and
    /// `--no-node` (the child is the front door's, not Node's).
    pub remote_child: std::sync::OnceLock<Arc<crate::remote_child::RemoteChild>>,
    pub remote_screen: std::sync::OnceLock<Arc<remote_screen::RemoteScreen>>,
    pub remote_ws: std::sync::OnceLock<Arc<crate::ws_remote_screen::RemoteScreenWs>>,
    pub remote_annotation: std::sync::OnceLock<Arc<remote_annotation::RemoteAnnotation>>,
    pub skydive: Arc<crate::skydive::State>,
    pub auth: Arc<crate::auth_control::Bridge>,
    pub source_workspaces: tokio::sync::OnceCell<Arc<source_workspaces::Runtime>>,
    pub(crate) native_chat: Arc<crate::ws_chat_native::Host>,
    pub(crate) router_tools: std::sync::OnceLock<crate::router_tools::RouterTools>,
    pub(crate) terminals: crate::terminal::TerminalManager,
    pub(crate) ops_terminal: crate::terminal::ops::OpsTerminal,
    pub(crate) host_lifecycle: host_lifecycle::Lifecycle,
    pub(crate) host_doctors: host_doctor::Doctors,
    pub(crate) scan_history: scan::ScanHistory,
    pub(crate) codex_proxy_trace: system::ProxyTrace,
    pub lan_only: bool,
    pub allow_remote: bool,
    pub allow_legacy_token_query: bool,
    git_push_states: directory_list::PushStates,
    pub git_credentials: Arc<multicc_core::git_credentials::GitCredentialStore>,
    pub(crate) ws_clients: repo_operations::Gauge,
    battery: host_battery::Reader,
    pub(crate) power: Arc<host_power::Power>,
    vapid_key: tokio::sync::OnceCell<String>,
    push_delivery: web_push::PushDelivery,
    pub(crate) workspace_stream: Arc<workspace_stream::WorkspaceStream>,
    notifications: notification_reads::Config,
    bind_host: String,
    public_port: u16,
    /// When this front door started. `--no-node` has no child whose
    /// `process.uptime()` the server-core probes could report, so `/healthz`
    /// answers this process's own uptime instead (`server_core::local_healthz`).
    pub started: std::time::Instant,
    /// Node handled each of these requests to completion on one thread; the
    /// read-modify-write of a store must not interleave here either.
    store_lock: Mutex<()>,
    pub tickets: Mutex<DownloadTickets>,
    /// One quota-history handle per process, like the Node adapter: the first
    /// failed open is permanent (src/quota/provider-quota-history.js).
    pub provider_limit_history: provider_limit_history::Shared,
    /// The extracted model list, kept for the process lifetime like the
    /// retired Node module cache; src/claude-models.js reads the persisted
    /// copy for spawn/list callers.
    pub claude_models: claude_models::Shared,
    /// The global-usage aggregate and its 120s cache (was src/token-global.js).
    pub token_usage_global: token_usage_global::Shared,
    /// One sync request at a time, like the retired Node handler, which ran a
    /// whole request synchronously on the event loop.
    pub subagent_defaults: tokio::sync::Mutex<()>,
    /// The vault answered each request to completion on one thread in Node;
    /// every route here awaits one host round trip, so serialize them.
    pub secrets_vault: tokio::sync::Mutex<()>,
    /// `src/routes/providers.js` ran each write handler to completion on the
    /// event loop; these routes await host round trips instead.
    pub providers_write: tokio::sync::Mutex<()>,
    /// `src/routes/session-git.js` ran each merge/sync/rebase/cleanup handler
    /// to completion on the event loop; these routes await host round trips
    /// that mutate real worktrees, so serialize them.
    pub session_git_write: tokio::sync::Mutex<()>,
    /// `src/task-shell/routes.js` ran each write handler to completion on the
    /// event loop; these routes await host round trips that mutate the task
    /// store, so serialize them.
    pub task_shell_write: tokio::sync::Mutex<()>,
    /// `src/routes/session-admin.js` ran each write handler to completion on
    /// the event loop; these routes await host round trips that mutate the
    /// classify state machine, so serialize them.
    pub(crate) session_merge: Arc<session_merge::Cache>,
    pub(crate) inflight_auto_commit: Mutex<std::collections::HashSet<String>>,
    pub(crate) inflight_auto_sync: Mutex<std::collections::HashSet<String>>,
    pub(crate) channels: resident_channels::Registry,
    pub(crate) aux_jobs: std::sync::OnceLock<Arc<aux_runtime::Runtime>>,
    pub(crate) inflight_classify:
        tokio::sync::Mutex<std::collections::HashMap<String, turn_classify::InflightEntry>>,
    pub(crate) scan_classify_cooldown:
        Mutex<std::collections::HashMap<String, turn_classify::ScanCooldownEntry>>,
    pub(crate) air_topic_batch: tokio::sync::Mutex<()>,
    pub(crate) inflight_board_classify: tokio::sync::Mutex<std::collections::HashSet<String>>,
    pub(crate) cron_execution: cron_runtime::ExecutionLocks,
    pub(crate) cron_lock: tokio::sync::Mutex<()>,
    pub session_admin_write: tokio::sync::Mutex<()>,
    /// `src/routes/session-memory.js`, `session-bundle.js`, `session-lifecycle.js`,
    /// `session-create.js`, `session-meta.js` and `session-profile.js` ran each
    /// write handler to completion on the event loop; these routes await host
    /// round trips that mutate session records, spawn or kill CLI children,
    /// re-stage configuration and fork transcripts, so serialize them.
    pub session_routes_write: tokio::sync::Mutex<()>,
    /// `src/machines.js`, `src/routes/share.js` and `src/routes/workspaces.js`
    /// ran each write handler to completion on the event loop; these routes
    /// await host round trips that mutate the machine registry, its grants, a
    /// share record, the WS-ticket table and the workspace hibernation store,
    /// so serialize them.
    pub share_machine_write: tokio::sync::Mutex<()>,
    /// Serializes the host-and-system operations cluster (restart/update,
    /// `.env` writes, macOS settings, shell jobs).
    pub host_ops_write: Arc<tokio::sync::Mutex<()>>,
    pub orchestration_write: tokio::sync::Mutex<()>,
    pub(crate) orchestration: orchestration_routes::Scheduler,
    pub cross_machine_hub: Arc<multicc_core::cross_machine_dispatch::CrossMachineHub>,
    /// Serializes the release-asset/chat-history writes (the one-time UDID
    /// token issue and consume, and the transcript message delete).
    pub release_history_write: tokio::sync::Mutex<()>,
    /// `src/routes/task-planning.js`, `src/routes/task-board.js`,
    /// `src/routes/task-goal.js` and `src/task-shell/attribution-settings.js`
    /// ran each write handler to completion on the event loop; these routes
    /// await host round trips that mutate the board file, the task store, the
    /// chat-session binding and the retention flights, so serialize them.
    pub task_routes_write: tokio::sync::Mutex<()>,
    /// `src/push/*` mounted its write routes on one Node thread; the retired
    /// handlers mutated the shared subscription and device Maps, so serialize
    /// the host round trips that write them.
    pub push_write: tokio::sync::Mutex<()>,
    /// `src/workspace/air-routes.js` ran each write handler to completion on
    /// the event loop; these routes await host round trips that mutate pins,
    /// todos, tasks and worktrees, so serialize them.
    pub air_write: tokio::sync::Mutex<()>,
    pub(crate) air_read_model: Arc<Mutex<air_routes::native::Index>>,
    /// `src/events/routes.js`, `src/triggers/index.js` and the global-rule
    /// write path ran each handler to completion on the event loop; these
    /// routes await host round trips that mutate the rule store, session
    /// records and trigger timers, so serialize them.
    pub event_write: tokio::sync::Mutex<()>,
    pub(crate) event_engine: Arc<event_engine::EventEngine>,
    /// The nine quota & pricing modules ran each write handler to completion
    /// on the event loop; these routes await host round trips that refresh the
    /// price table, open login windows, install arkcli and rewrite the
    /// quota-bar cache, so serialize them.
    pub quota_write: tokio::sync::Mutex<()>,
    /// The eight account / credential modules ran each write handler to
    /// completion on the event loop; these routes await host round trips that
    /// write the keychain, account records and login-terminal sessions, so
    /// serialize them.
    pub account_write: tokio::sync::Mutex<()>,
    /// `src/routes/voice-gateway.js` ran each write handler synchronously; the
    /// ensure/remove routes here await one host round trip instead.
    pub voice_gateway_write: tokio::sync::Mutex<()>,
    /// `src/routes/voice-gateway-global.js` also ran the whole launch flow and
    /// every write to completion on the event loop; these routes await several
    /// host round trips each.
    pub voice_runtime_write: tokio::sync::Mutex<()>,
    /// Serializes registry commits, service lifecycle, and scoped memory
    /// writes. Service probes validate their snapshot before writing back.
    pub docs_memory_write: tokio::sync::Mutex<()>,
    /// `src/directory/service.js` ran each write handler (register, sample,
    /// reorder, update, delete, push, commit, layout writes) to completion on
    /// the event loop; these routes await host round trips that mutate the
    /// directory table, the filesystem, git repos and the layout file.
    pub directory_write: tokio::sync::Mutex<()>,
    /// `src/routes/voice.js` ran the feedback / hotword-reject / vocab-delete /
    /// settings / asr-model handlers to completion on the event loop; these
    /// routes await one host round trip instead. refine / confirm /
    /// progress-summary only enqueue auxiliary work and are not serialized.
    pub voice_routes: tokio::sync::Mutex<()>,
    /// Pure-Rust voice subsystem (settings, ASR downloader, Qwen Audio runtime
    /// installer/supervisor, launch registry, and `/voice-gateway/web` proxy).
    pub voice_native: Arc<voice_native::VoiceNativeRuntime>,
    /// Pure-Rust CLI version/install/upgrade state & job table.
    pub cli_tools: cli_tools_native::CliToolsState,
    /// The observation cache the retired Node route wrote, plus the
    /// process-local single-flight table and the system-proxy slot. `Arc` lets
    /// the leader query outlive the HTTP request that started it.
    pub account_subscription: Arc<account_subscription::Shared>,
    /// The front door's single outbound HTTP exit: proxy discovery, NO_PROXY
    /// and loopback rules are the Node runtime's (`src/network/outbound.js`).
    pub outbound: crate::outbound::Outbound,
    /// The package root (`--cwd`): version-check reads `package.json` and
    /// `.multicc_channel` from it.
    pub package_root: PathBuf,
    /// `os.homedir()`: the official-account store lives under it.
    pub home_dir: PathBuf,
    /// The Node child's `process.cwd()` (physical path): what `path.resolve`
    /// resolves a relative download path against.
    pub node_cwd: String,
}

/// `process.cwd()` of a child started in `dir`: getcwd(3) reports the
/// physical path, so symlinks are resolved; Windows drops the `\\?\` prefix.
fn physical_dir(dir: &Path) -> String {
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let text = real.to_string_lossy().into_owned();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if cfg!(windows) && rest.as_bytes().get(1) == Some(&b':') => rest.to_string(),
        _ => text,
    }
}

fn env_text(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

impl App {
    /// The Node package root is the directory of the script we run (Node's
    /// `__dirname` resolves symlinks, so canonicalize like it does).
    pub fn public_port(&self) -> u16 {
        self.public_port
    }

    pub fn package_root(options: &ServeOptions) -> PathBuf {
        options.cwd.clone()
    }

    pub(crate) fn data_root_from_env(package_root: &Path) -> PathBuf {
        let raw_data = env_text("MULTICC_DATA_DIR");
        let raw_data = js_trim(&raw_data);
        if raw_data.is_empty() {
            package_root.to_path_buf()
        } else {
            package_root.join(raw_data)
        }
    }

    pub fn from_env(options: &ServeOptions, policy: &NetworkPolicy) -> Self {
        let package_root = Self::package_root(options);
        let data_root = Self::data_root_from_env(&package_root);
        let home_dir = user_home();
        let subscriptions = Arc::new(account_subscription::Shared::new(&data_root));
        let voice_native = Arc::new(voice_native::VoiceNativeRuntime::new(
            &package_root,
            &data_root,
            &home_dir,
            policy.port,
        ));
        let git_credentials = Arc::new(multicc_core::git_credentials::GitCredentialStore::new(
            &data_root,
        ));
        Self {
            public_dir: package_root.join("public"),
            data_root: data_root.clone(),
            session_records: OnceLock::new(),
            services: std::sync::OnceLock::new(),
            external_workspaces: std::sync::OnceLock::new(),
            remote_child: std::sync::OnceLock::new(),
            remote_screen: std::sync::OnceLock::new(),
            remote_ws: std::sync::OnceLock::new(),
            remote_annotation: std::sync::OnceLock::new(),
            skydive: crate::skydive::new_state(&data_root),
            auth: Arc::new(crate::auth_control::Bridge::default()),
            source_workspaces: tokio::sync::OnceCell::new(),
            native_chat: Arc::new(crate::ws_chat_native::Host::default()),
            router_tools: Default::default(),
            terminals: Default::default(),
            ops_terminal: Default::default(),
            host_lifecycle: host_lifecycle::Lifecycle::new(options.stdin_lifeline),
            host_doctors: host_doctor::Doctors::default(),
            scan_history: scan::ScanHistory::default(),
            codex_proxy_trace: system::ProxyTrace::default(),
            lan_only: policy.lan_only,
            allow_remote: policy.allow_remote,
            allow_legacy_token_query: env_enabled(&env_text("MULTICC_ALLOW_LEGACY_TOKEN_QUERY")),
            git_push_states: directory_list::PushStates::default(),
            git_credentials,
            ws_clients: Default::default(),
            battery: host_battery::Reader::default(),
            power: Arc::new(host_power::Power::new(&home_dir, &package_root)),
            vapid_key: tokio::sync::OnceCell::new(),
            push_delivery: web_push::PushDelivery::default(),
            workspace_stream: Arc::new(workspace_stream::WorkspaceStream::default()),
            notifications: notification_reads::Config::from_env(),
            bind_host: policy.host.clone(),
            public_port: policy.port,
            started: std::time::Instant::now(),
            store_lock: Mutex::new(()),
            tickets: Mutex::new(DownloadTickets::new()),
            provider_limit_history: Mutex::new(provider_limit_history::State::default()),
            claude_models: Mutex::new(claude_models::State::default()),
            token_usage_global: Mutex::new(token_usage_global::State::default()),
            subagent_defaults: tokio::sync::Mutex::new(()),
            secrets_vault: tokio::sync::Mutex::new(()),
            providers_write: tokio::sync::Mutex::new(()),
            session_git_write: tokio::sync::Mutex::new(()),
            task_shell_write: tokio::sync::Mutex::new(()),
            session_merge: Default::default(),
            inflight_auto_commit: Default::default(),
            inflight_auto_sync: Default::default(),
            channels: Default::default(),
            aux_jobs: Default::default(),
            inflight_classify: Default::default(),
            scan_classify_cooldown: Default::default(),
            air_topic_batch: Default::default(),
            inflight_board_classify: Default::default(),
            cron_execution: Default::default(),
            cron_lock: Default::default(),
            session_admin_write: tokio::sync::Mutex::new(()),
            session_routes_write: tokio::sync::Mutex::new(()),
            share_machine_write: tokio::sync::Mutex::new(()),
            host_ops_write: Arc::default(),
            orchestration_write: tokio::sync::Mutex::new(()),
            orchestration: Default::default(),
            cross_machine_hub: Arc::new(
                multicc_core::cross_machine_dispatch::CrossMachineHub::new(),
            ),
            release_history_write: tokio::sync::Mutex::new(()),
            task_routes_write: tokio::sync::Mutex::new(()),
            push_write: tokio::sync::Mutex::new(()),
            air_write: tokio::sync::Mutex::new(()),
            air_read_model: Default::default(),
            quota_write: tokio::sync::Mutex::new(()),
            account_write: tokio::sync::Mutex::new(()),
            event_write: tokio::sync::Mutex::new(()),
            event_engine: Arc::new(event_engine::EventEngine::default()),
            docs_memory_write: tokio::sync::Mutex::new(()),
            directory_write: tokio::sync::Mutex::new(()),
            voice_gateway_write: tokio::sync::Mutex::new(()),
            voice_runtime_write: tokio::sync::Mutex::new(()),
            voice_routes: tokio::sync::Mutex::new(()),
            voice_native,
            cli_tools: cli_tools_native::CliToolsState::new(),
            account_subscription: subscriptions,
            outbound: crate::outbound::Outbound::from_process(),
            package_root,
            home_dir,
            node_cwd: physical_dir(&options.cwd),
        }
    }

    pub(crate) fn session_records(&self) -> Result<Arc<SessionRecords>, String> {
        self.session_records
            .get()
            .cloned()
            .ok_or_else(|| "session records are not initialized".to_owned())
    }

    /// The auth gate in front of every claimed route. Node's
    /// `authorizeScopedRequest` and the ordinary credential run in one order;
    /// only the fleet half is async because its live share state sits behind
    /// the source control channel (see [`scoped_auth`]). `peer` stays the
    /// address from the PROXY line, so locality is judged on the real
    /// requester rather than the front door's loopback.
    pub(crate) async fn gate(
        &self,
        ctx: &RequestCtx,
        peer: &str,
        snapshot: &multicc_core::auth_runtime::Snapshot,
    ) -> Option<Response<Body>> {
        let policy = GatePolicy {
            access_token: snapshot.secret.clone(),
            lan_only: self.lan_only,
            allow_legacy_token_query: self.allow_legacy_token_query,
        };
        let now_ms = now_ms();
        let request = GateRequest {
            method: ctx.method.as_str(),
            path: &ctx.path,
            original_url: &ctx.original_url,
            peer,
            headers: &ctx.headers,
            now_ms,
        };
        // `authorizeScopedRequest` is `machines.authorize(req) || fleet...`, so
        // the share store is asked only when the machine scope did not already
        // allow this request (server.js:421). Both halves are read live: the
        // machine registry from the data root, the share record and membership
        // through the child's source control port.
        let machine_scoped = match http_gate::machine_credential(&request) {
            Some(credential) => {
                let root = self.data_root.clone();
                let credential = credential.to_owned();
                let method = ctx.method.as_str().to_owned();
                let route = ctx.original_url.clone();
                Some(
                    tokio::task::spawn_blocking(move || {
                        multicc_core::machines::authorize(
                            &root.to_string_lossy(),
                            &credential,
                            &method,
                            &route,
                        )
                        .is_some()
                    })
                    .await
                    .unwrap_or(false),
                )
            }
            None => None,
        };
        let fleet_scoped =
            machine_scoped != Some(true) && scoped_auth::fleet_scoped(self, ctx).await;
        let decision = http_gate::authorize(
            &policy,
            &request,
            machine_scoped,
            |ticket| {
                self.tickets
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .verify(ticket, &ctx.original_url, now_ms)
            },
            fleet_scoped,
        );
        match decision {
            GateDecision::Allow => None,
            GateDecision::PeerRejected => Some(express::json(
                ctx,
                403,
                &http_gate::public_peer_rejected_dto(&ctx.ids),
                &[],
            )),
            GateDecision::AuthRequired => Some(express::json(
                ctx,
                403,
                &http_gate::auth_required_dto(&ctx.ids),
                &[],
            )),
            GateDecision::LoginRedirect(location) => Some(express::redirect(ctx, &location)),
        }
    }
}

/// `Date.now()`.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_home_uses_the_windows_profile_and_preserves_unix_home() {
        let profile = Some(r"C:\Users\pat".into());
        let home = Some("/home/pat".into());
        assert_eq!(
            select_user_home(true, profile.clone(), home.clone()),
            PathBuf::from(r"C:\Users\pat")
        );
        assert_eq!(
            select_user_home(false, profile, home.clone()),
            PathBuf::from("/home/pat")
        );
        assert_eq!(
            select_user_home(true, Some("".into()), home),
            PathBuf::from("/home/pat")
        );
    }

    fn scratch(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "multicc-gateway-{tag}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[tokio::test]
    async fn subscription_panic_releases_the_single_flight_slot() {
        let dir = scratch("subscription-panic");
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Arc::new(account_subscription::Shared::new(&dir));
        let first = shared
            .run_with("claude\0panic".to_string(), || async {
                panic!("injected query panic");
            })
            .await;
        assert_eq!(first, serde_json::json!({"status":"unavailable"}));
        // The guard removed the dead slot, so a fresh request runs a fresh
        // query instead of waiting on the panicked sender forever.
        let second = shared
            .run_with("claude\0panic".to_string(), || async {
                serde_json::json!({"status":"ok","value":1})
            })
            .await;
        assert_eq!(second["status"], "ok");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn subscription_waiters_share_one_query_and_survive_a_dropped_waiter() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = scratch("subscription-abort");
        std::fs::create_dir_all(&dir).unwrap();
        let shared = Arc::new(account_subscription::Shared::new(&dir));
        let calls = Arc::new(AtomicUsize::new(0));
        let attempt = |shared: Arc<account_subscription::Shared>, calls: Arc<AtomicUsize>| {
            tokio::spawn(async move {
                shared
                    .run_with("codex\0abort".to_string(), move || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                        serde_json::json!({"status":"ok","value":42})
                    })
                    .await
            })
        };
        let first = attempt(shared.clone(), calls.clone());
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let second = attempt(shared.clone(), calls.clone());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        first.abort();
        let answer = second.await.unwrap();
        assert_eq!(answer["value"], 42);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
