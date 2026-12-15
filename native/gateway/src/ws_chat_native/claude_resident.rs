//! Session-owned Claude execution. The caller persists the parked identity
//! before exposing turn completion and owns cleanup on every failure.
use super::{launch, provider, shell, ClaudeResident};
use crate::cli_relay_client::LocalRouterConfig;
use multicc_core::{
    chat_turn_host::{self, Outcome, ResidentClaude, RunResult},
    claude_process::StartInput,
    writer_group,
};
use serde_json::Value;
use std::future::Future;
use tokio::sync::oneshot;

#[allow(clippy::too_many_arguments)]
pub(super) async fn run<F, Fut, Started, StartFuture>(
    options: StartInput,
    previous: Option<ClaudeResident>,
    proxy: Option<provider::Proxy>,
    writer: Option<shell::Writer>,
    guard_turn: &str,
    contract: String,
    prompt: &str,
    uuid: &str,
    cancel: oneshot::Receiver<()>,
    router: Option<&LocalRouterConfig>,
    emit: F,
    started: Started,
) -> (RunResult, Option<ClaudeResident>)
where
    F: FnMut(Value) -> Fut,
    Fut: Future<Output = ()>,
    Started: FnOnce(i32) -> StartFuture,
    StartFuture: Future<Output = Result<(), String>>,
{
    let mut resident = if let Some(mut resident) = previous {
        // The candidate proxy is unused: the live process keeps its original
        // proxy, whose complete provider/config digest matched before reuse.
        // Transfer the new turn's failover context onto the live proxy so
        // mid-turn 429 failover stays bound to the current turn.
        if let (Some(live_proxy), Some(incoming_proxy)) =
            (resident.proxy.as_ref(), proxy.as_ref())
        {
            live_proxy
                .transfer_failover_context_from(incoming_proxy)
                .await;
        }
        drop(proxy);
        if let Err(error) = started(resident.lane.pid()).await {
            let stopped = resident.lane.close(false).await;
            return (
                RunResult {
                    outcome: Outcome::Failed(error),
                    writer_stopped: stopped,
                },
                None,
            );
        }
        let servers = match router {
            Some(router) => launch::resident_router_servers(&options, router),
            None => Ok(options
                .launch
                .mcp_servers
                .clone()
                .unwrap_or_else(|| serde_json::json!({}))),
        };
        if servers.is_err()
            || resident
                .lane
                .set_mcp_servers(servers.unwrap_or(Value::Null))
                .await
                .is_err()
        {
            let stopped = resident.lane.close(false).await;
            return (
                RunResult {
                    outcome: Outcome::Failed("Claude MCP update failed".into()),
                    writer_stopped: stopped,
                },
                None,
            );
        }
        resident
    } else {
        let lane = match ResidentClaude::start(options, started).await {
            Ok(lane) => lane,
            Err(result) => return (result, None),
        };
        let birth = u32::try_from(lane.pid())
            .ok()
            .and_then(writer_group::birth)
            .unwrap_or_default();
        ClaudeResident {
            lane,
            proxy,
            writer,
            guard_turn: guard_turn.to_owned(),
            birth,
            contract,
            last_end: None,
        }
    };
    let outcome = resident.lane.turn(prompt, uuid, cancel, emit).await;
    // A missing birth identity cannot be recovered safely after a crash.
    if !resident.birth.is_empty()
        && resident.lane.reusable()
        && matches!(&outcome, Outcome::Result(event) if chat_turn_host::completed_result(event))
    {
        return (
            RunResult {
                outcome,
                writer_stopped: false,
            },
            Some(resident),
        );
    }
    let stopped = resident
        .lane
        .close(matches!(outcome, Outcome::Cancelled))
        .await;
    (
        RunResult {
            outcome,
            writer_stopped: stopped,
        },
        None,
    )
}
