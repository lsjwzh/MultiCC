pub mod acp_bridge;
pub mod acp_launch;
mod binding_io;
mod claude_official_oauth;
mod claude_sdk_route;
mod cli_accounts;
mod cli_environment;
mod cli_switch_ports;
mod codex_homes;
mod codex_official_relay;
mod cpr_host;
mod docs_memory_host;
mod docs_registry;
mod doctor_llm_loop;
mod doctor_service;
mod doctor_tools;
mod dsh_adapter;
mod egress_ip_monitor;
pub mod employee_host;
mod event_push_ports;
mod folder_memory;
mod gateway_chat_bridge;
mod host_bridge_ports;
mod host_ops_host;
mod im_channels;
mod memory_browser;
mod notes_store;
mod orchestration_draft;
mod orchestration_native_store;
mod outbox_runtime;
mod provider_router_runtime;
mod providers_host_runtime;
mod qwen_audio_installer;
mod qwen_audio_supervisor;
mod resident_provider_routes;
mod router_mcp;
mod router_mcp_transport;
mod runtime_bridge_ports;
mod server_host;
mod session_memory_runtime;
mod session_policy;
mod signal_ports;
mod task_shell_ports;
mod usage_limit_host;
mod voice_acp_bridge;
use multicc_core::{search::SearchIndex, usage};
use napi::{bindgen_prelude::AsyncTask, Env, Result, Task};
use napi_derive::napi;
use std::{sync::Arc, time::Instant};
mod account_reader;
mod admission_progress;
pub mod agy_accounts;
pub mod agy_stream;
pub mod air_storage_notice;
pub mod air_task_list;
pub mod air_todo_ignore;
mod api_contract;
pub mod api_error_host;
pub mod api_error_policy;
pub mod api_error_text;
mod ark_quota;
mod artifact_cleanup;
pub mod artifact_reference;
pub mod assist_snapshots;
pub mod auth_security;
mod auth_ticket_projection;
pub mod auto_provider_config;
pub mod auto_provider_handoff;
mod auto_provider_host;
pub mod auto_provider_policy;
pub mod auto_provider_pricing;
pub mod auto_provider_routing;
pub mod auto_provider_runtime;
mod auto_route_notes;
pub mod aux_verdict_health;
pub mod background_hold;
mod bridge_config;
mod bridge_gateway;
pub mod code_revision;
mod codex_rollout_host;
pub mod context_excerpt;
pub mod cross_machine_dispatch;
pub mod delivery_class;
pub mod delivery_evidence;
mod detached_result;
pub mod doctor_host;
mod gateway_child;
mod global_proxy;
mod host_env;
mod migration_gate;
pub mod notify_settings;
pub mod orchestration_command;
mod provider_defaults_view;
mod provider_error_fields;
mod quota_runtime;
mod record_facades;
mod refresh_health;
mod runtime_security;
pub mod workspace_release;
pub mod zcode_app_server;
pub mod zcode_engine;
pub mod zcode_session;

mod account_catalogs;
mod account_login_routes;
pub mod adapter_host;
mod air_index_host;
mod air_sync_host;
mod apk_distribution;
mod app_paths;
mod asr_local;
mod asr_model_installer;
mod aux_goal_host;
mod aux_run_routes;
mod background_runtime;
pub mod background_tasks;
mod battery_guard;
mod board_domain_facade;
mod board_operations;
mod captured_response;
mod captured_routes;
pub mod cc_switch;
mod channel_host;
mod channel_registry;
pub mod chat_connect_frames;
pub mod chat_context_rotation;
mod chat_error_history;
pub mod chat_events;
pub mod chat_finalize;
pub mod chat_finalize_execution;
mod chat_finalize_host;
pub mod chat_history;
pub mod chat_history_repository;
pub mod chat_history_runtime;
mod chat_host;
pub mod chat_notices;
mod chat_platform_bridge;
pub mod chat_turn_effects;
pub mod chat_turn_lifecycle;
pub mod chat_work_admission;
mod chat_ws_control;
pub mod classify_machine;
pub mod classify_vocab;
mod claude_adapter;
mod claude_egress_host;
pub mod claude_lane;
pub mod claude_settings_override;
mod claude_usage_queue;
mod cli_account_routes;
pub mod cli_adapters;
pub mod cli_capability;
mod cli_catalog_host;
pub mod cli_catalog_views;
pub mod cli_completion;
pub mod cli_provider_registry;
pub mod cli_switch;
mod cli_switch_host;
pub mod cli_switch_runtime;
mod cli_switch_state;
pub mod cli_tools_host;
pub mod cli_tools_runtime;
mod codex_account_refresh;
pub mod codex_provider_home;
mod commander_migration;
mod commander_startup;
pub mod cpr;
mod directory_layout;
mod directory_module;
pub mod directory_repository;
mod dispatch_busy;
mod dispatch_progress;
pub mod event_host;
pub mod events;
pub mod exact_secret;
mod fcm_transport;
mod file_transfer_host;
mod git_service;
mod goal_precheck;
pub mod guard;
pub mod handoff_zip;
mod hibernation_runtime;
mod history_host;
mod host_battery;
mod host_composition;
mod host_methods;
mod host_power_services;
pub mod host_prompts;
mod host_read_operations;
mod host_read_routes;
mod host_system_relay;
mod hotword_corrector;
pub mod http_entry;
pub mod http_error_map;
mod ios_distribution;
mod ios_udid;
pub mod jev_client;
mod journal_records;
pub mod js_bridge;
mod js_iteration;
mod js_live;
mod json_compression;
mod lifecycle;
mod liveness;
pub mod machines;
mod macos_agent_build;
mod macos_agent_provision;
mod macos_power;
mod memo_controller;
mod memo_file_port;
mod memo_runtime;
mod memory_browser_graph;
mod memory_distill;
pub mod message_composer;
pub mod missing_resume_recovery;
pub mod model_default;
pub mod model_request_policy;
pub mod model_stream_progress;
pub mod monitor_admission;
pub mod monitor_control;
pub mod native_queue;
mod native_session_guard;
mod native_session_guard_host;
pub mod native_session_probe;
pub mod network_policy;
pub mod node_fs_error;
mod observability_host;
pub mod opencode_context;
mod opencode_context_host;
pub mod opencode_error;
pub mod orchestration_json;
pub mod orchestration_owner;
pub mod orchestration_runtime;
pub mod orchestration_store;
mod outbound_proxy_host;
mod outbound_sdk;
pub mod path_safety;
mod plugin_catalog_host;
mod plugin_installer_host;
mod plugins_routes_host;
mod portable_git;
pub mod post_turn_router;
mod power_daemon;
pub mod process_close;
pub mod process_spawn_args;
pub mod provider_attempt_creation;
pub mod provider_attempt_identity;
pub mod provider_attempt_lifecycle;
pub mod provider_attempt_route;
mod provider_attempt_runtime;
pub mod provider_authorization;
mod provider_catalog_adapters;
pub mod provider_claude_proxy_policy;
pub mod provider_event_policy;
pub mod provider_invocation;
mod provider_management;
pub mod provider_outcome;
pub mod provider_producers;
mod provider_reassign;
pub mod provider_registry;
mod provider_scrub;
mod provider_selection_host;
pub mod provider_settings_config;
mod provider_shadow_recorder;
pub mod provider_terminal_routes;
pub mod provider_writes;
mod proxy_trace;
pub mod public_session_access;
pub mod publication;
pub mod quota_guard;
pub mod quota_history;
pub mod quota_rejection;
mod relay_model_catalog;
mod release_asset_routes;
mod release_history_host;
mod repo_actor;
pub mod request_timer;
pub mod request_watch;
pub mod resident_pool;
pub mod retry_policy;
mod route_response;
mod router_host;
mod router_tool_runtime;
mod runtime_homes;
mod sakura_launcher;
pub mod schedule_recovery_live;
pub mod search_diversity;
mod search_runtime;
mod search_slice;
pub mod search_tokens;
pub mod secret_audit;
mod secret_tools;
pub mod session_create_record;
pub mod session_delivery;
pub mod session_dto;
pub mod session_hibernation_reclaimer;
pub mod session_login_terminal;
pub mod session_pending_configuration;
pub mod session_persistence;
pub mod session_ports;
pub mod session_subagent;
mod session_work_host;
mod session_work_scheduler;
pub mod session_work_selection;
mod skill_converter;
mod skill_sync_routes;
mod skill_sync_runtime;
pub mod sqlite;
mod sqlite_compat;
pub mod state_bootstrap;
pub mod subagent_defaults;
pub mod task_board;
pub mod task_board_classification;
pub mod task_board_followup;
pub mod task_board_groups;
mod task_board_host;
pub mod task_board_planning;
pub mod task_board_queue;
mod task_board_runtime;
mod task_board_seed;
pub mod task_board_start;
pub mod task_board_transcript;
pub mod task_board_view;
pub mod task_candidates;
pub mod task_context;
mod task_context_host;
pub mod task_display_attribution;
pub mod task_domain;
mod task_facts;
mod task_first_migration;
pub mod task_history_retention;
mod task_planning_handlers;
pub mod task_read_model;
pub mod task_relations;
mod task_relocate;
pub mod task_routing;
pub mod task_run_context;
mod task_search_host;
mod task_search_routes;
pub mod task_shell_capacity;
pub mod task_shell_host;
mod task_shell_owner;
pub mod task_short_code;
mod task_state_store;
pub mod task_store;
mod terminal_host;
pub mod terminal_target;
mod tmux_recovery;
pub mod transcript_prune;
mod tts_service;
mod tunnel;
pub mod turn_chat_socket;
pub mod turn_end_evidence;
mod turn_engine;
mod turn_event_journal;
pub mod turn_event_replay;
pub mod turn_ledger_contract;
mod turn_process_close;
pub mod turn_progress;
mod turn_progress_facade;
pub mod turn_request;
pub mod turn_runtime_store;
pub mod turn_state;
pub mod unattended;
mod unattended_host;
mod unattended_routes;
mod unattended_runtime;
mod unlock_keychain;
mod unlock_probe;
mod upstream_diagnostics;
pub mod vendor_login;
pub mod vendor_model_catalog;
pub mod virtual_provider;
mod voice_asr;
mod voice_gateway_host;
mod voice_host;
mod voice_io;
pub mod voice_readiness;
mod voice_router;
mod voice_routes;
mod voice_settings_host;
mod voice_upload;
mod voice_web_proxy;
mod voice_words;
pub mod windows_tools;
mod workspace_notes;
mod workspace_overview;
mod workspace_residency;
pub mod worktree_sync;
mod ws_queue_install;

#[napi(object)]
pub struct NativeResult {
    pub result: String,
    pub compute_ms: f64,
}

fn error(message: String) -> napi::Error {
    napi::Error::from_reason(message)
}

#[napi]
pub fn protocol_version() -> u32 {
    1
}

#[napi]
pub struct RustSearchIndex {
    inner: Arc<SearchIndex>,
    build_ms: f64,
}

pub struct Build {
    input: String,
}
impl Task for Build {
    type Output = (SearchIndex, f64);
    type JsValue = RustSearchIndex;
    fn compute(&mut self) -> Result<Self::Output> {
        let start = Instant::now();
        let index = SearchIndex::build(&self.input).map_err(error)?;
        Ok((index, start.elapsed().as_secs_f64() * 1000.0))
    }
    fn resolve(&mut self, _: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(RustSearchIndex {
            inner: Arc::new(output.0),
            build_ms: output.1,
        })
    }
}
#[napi]
pub fn build_search_index(input: String) -> AsyncTask<Build> {
    AsyncTask::new(Build { input })
}

pub struct Search {
    index: Arc<SearchIndex>,
    input: String,
}
impl Task for Search {
    type Output = NativeResult;
    type JsValue = NativeResult;
    fn compute(&mut self) -> Result<NativeResult> {
        let start = Instant::now();
        let result = self.index.search(&self.input).map_err(error)?;
        Ok(NativeResult {
            result,
            compute_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
    fn resolve(&mut self, _: Env, output: NativeResult) -> Result<NativeResult> {
        Ok(output)
    }
}
#[napi]
impl RustSearchIndex {
    #[napi(getter)]
    pub fn build_ms(&self) -> f64 {
        self.build_ms
    }
    #[napi]
    pub fn search(&self, input: String) -> AsyncTask<Search> {
        AsyncTask::new(Search {
            index: self.inner.clone(),
            input,
        })
    }
}

pub struct Usage {
    input: String,
}
impl Task for Usage {
    type Output = NativeResult;
    type JsValue = NativeResult;
    fn compute(&mut self) -> Result<NativeResult> {
        let start = Instant::now();
        let result = usage::compute(&self.input).map_err(error)?;
        Ok(NativeResult {
            result,
            compute_ms: start.elapsed().as_secs_f64() * 1000.0,
        })
    }
    fn resolve(&mut self, _: Env, output: NativeResult) -> Result<NativeResult> {
        Ok(output)
    }
}
#[napi]
pub fn compute_usage(input: String) -> AsyncTask<Usage> {
    AsyncTask::new(Usage { input })
}

mod claude_oauth_refresh;
pub mod claude_refresh;
pub mod codex_adapter;
pub mod codex_app_adapter;
pub mod codex_background;
pub mod codex_models;
pub mod codex_session_file;

pub mod provider_host;
mod provider_host_values;
mod provider_service;

pub mod air_cache_host;
pub mod air_routes_host;
pub mod board_store_host;
pub mod cli_login_auth;
pub mod codex_image_bridge;
pub mod codex_oauth_refresh;
pub mod http_errors;
mod image_bridge_runtime;
mod provider_binding;
mod responses_history;
mod role_token_runtime;
mod role_token_tracker;
pub mod selection;
pub mod task_worktree_host;
pub mod usage_observed;

pub mod auth_routes;
mod auth_runtime;

mod relay_share_facade;
pub mod relay_shares;

pub mod cli_upstream_version;
mod directory_helpers;
mod directory_host;
mod directory_suitability;
pub mod homebrew_takeover;
mod js_host_value;
mod legacy_stream;
pub mod limit_cache_recorder;
mod live_task_domain;
mod machine_host;
pub mod model_timeout_recovery;
pub mod operation_admit_live;
pub mod outbox_claim_live;
pub mod provider_balance_target;
pub mod provider_limit_store;
pub mod provider_limit_sync;
mod proxy_broadcast;
mod public_safety;
pub mod push_notification_copy;
pub mod quota_bar_view;
mod record_maps;
pub mod request_locality;
mod request_locality_api;
pub mod schedule_claim_live;
pub mod schedule_insert_queued_live;
pub mod schedule_lifecycle_live;
pub mod schedule_note_queued_live;
pub mod schedule_settle_live;
mod server_core_host;
mod session_git_runtime;
mod session_memory_routes;
mod session_meta_routes;
mod session_records;
mod session_state;
mod session_state_service;
mod session_table_host;
mod state_store_host;
mod tmux_process;
mod tmux_runtime;
mod turn_ledger_runtime;
pub mod usage_limit_poll;
pub mod voice_hotword_list;
pub mod voice_hotword_pairs;
pub mod voice_speech;
pub mod voice_typed_terms;
pub mod wait_cancel_live;
pub mod wait_canonical;
mod wait_injector;
pub mod wait_resolve_live;
pub mod workspace_queues;
pub mod workspace_sharing;
mod workspace_sharing_host;
pub mod workspace_sockets;
mod workspace_state;
mod worktree_orphans;
pub mod writer_group;
pub mod ws_admission;
pub mod ws_host;
mod ws_router;
mod ws_terminal;

mod account_cache_host;
mod claude_quota_headers;
mod claude_sdk_config;
mod cli_usage_host;
mod egress_ip_policy;
mod host_api;
mod limit_recorder_host;
mod model_connect_watch;
mod official_usage_host;
mod provider_cache_host;
mod proxy_observer;
mod quota_bar_cache;
mod quota_guard_host;
mod quota_history_host;
mod usage_limit_wiring;
mod virtual_provider_host;

mod account_credential_reader;
mod agent_resources;
pub mod aux_http;
mod balance_routes_host;
pub mod codex_usage;
mod official_account_routes;
mod official_cli_login;
mod orchestration_host;
mod orchestration_routes;
mod quota_routes_host;
mod recurring;
pub mod secrets_vault;
mod server_restart_route;
mod session_bundle;
mod session_create_routes;
mod session_lifecycle;
mod session_profile;
mod skills;
mod token_usage;
mod tui_mirror;
mod update_route;
mod vault_routes_host;

mod session_admin_host;

mod dispatch_targeting;
mod dispatch_targeting_prompt;
mod gateway_host;

mod log_housekeeping;

mod claude_account_refresh;
mod workspace_runtime;

mod detached;

pub mod session_share;

mod task_lifecycle;

mod task_graph_context;
mod task_graph_routes;

mod task_routes_host;

mod workspace_admission;

mod held_turn_injection;

pub mod resident_pool_runtime;

mod sdk_bridges;

mod migration_page_worker;

mod cdpd;
mod developer_tools;
mod host_power_routes;
mod macos_privacy;
mod message_corpus;
mod ops_terminal;
mod providers_host_routes;
mod search_index;
mod subagent_defaults_host;

mod host_write_routes;
mod workspace_registry;
mod writer_escalation;

mod voice_proxy_host;

mod detached_client;

mod auto_provider_routing_host;
mod chat_file_work;
mod claude_sdk_stream;
mod cli_upstream_host;
mod codex_app_stream;
mod codex_official_oauth;
mod egress_fetch_host;
mod environment_doctor;
mod handoff_env;
mod lifecycle_support;
mod price_table;
mod quota_sources;
mod server_processes;
mod server_restart_host;
mod session_admin_route;
mod session_git_host;
mod session_queries;
mod share_routes_host;
mod stream_router;
mod task_goal;
mod task_orchestration;
mod turn_hook_installer;
mod turn_ledger_owner;
mod unattended_adapter;
mod update_runner_host;
mod windows_update_host;
