//! 出站网络故障域解析与轻量连通性预检闸门。
//!
//! 职责：
//! 1. 为每条线路计算归一化出站网络域 `EgressTarget`（`egress:<plugin>:<profile>` /
//!    `proxy:<scheme>://<host>:<port>` / `loopback:<port>` / `direct`）；
//! 2. 当发生网络/超时失败时，在触发 provider failover 之前以极低开销（纯 TCP/DNS，
//!    不发模型请求、不消耗 token、非 loopback 结果短缓存 6s）区分：
//!    - 本机离线（`LocalOffline`）→ 阻断切线且不惩罚任何线路；
//!    - 本地/专用代理不可达（`ProxyDown`）→ 仅屏蔽同 `egress_key`，允许切往直连或其他出口；
//!    - 瞬时抖动已恢复（`should_retry_same_provider`）→ 先原地短退避重试 1 次保住 Prompt Cache；
//!    - 仅单上游不可达（`UpstreamOnly`）→ 放行切线并预检候选可达性，避免无效盲切。

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex as SyncMutex, OnceLock};
use std::time::{Duration, Instant};

use multicc_core::egress_plugin;
use multicc_core::outbound_proxy;
use multicc_core::provider_catalog_snapshot;
use multicc_core::route_health::{
    self, is_loopback_egress_key, normalize_egress_key, FaultReport, NetworkFaultScope,
};
use serde_json::Value;
use tokio::net::TcpStream;

use crate::app::App;

const PROXY_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
const UPSTREAM_PROBE_TIMEOUT: Duration = Duration::from_millis(1_200);
const INTERNET_CANARY_TIMEOUT: Duration = Duration::from_millis(900);
const PROBE_CACHE_TTL: Duration = Duration::from_secs(6);
const PROBE_CACHE_MAX_ENTRIES: usize = 128;

/// 公共连通性对照端点（国内外双活，任一 TCP 443 可达即说明本机并非断网）。
const INTERNET_CANARIES: [(&str, u16); 2] = [("223.5.5.5", 443), ("1.1.1.1", 443)];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ws_chat_native) struct EgressTarget {
    pub upstream_url: Option<String>,
    pub proxy_url: Option<String>,
    pub egress_key: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ws_chat_native) enum TargetProbe {
    Reachable,
    ProxyUnreachable,
    UpstreamUnreachable,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ws_chat_native) struct NetworkDiagnosis {
    pub is_network_fault: bool,
    pub scope: NetworkFaultScope,
    pub egress_key: String,
    pub should_retry_same_provider: bool,
    pub require_different_egress: bool,
    pub block_failover: bool,
    pub user_hint: Option<String>,
}

impl NetworkDiagnosis {
    pub(in crate::ws_chat_native) fn non_network(egress_key: String) -> Self {
        Self {
            is_network_fault: false,
            scope: NetworkFaultScope::NotNetwork,
            egress_key,
            should_retry_same_provider: false,
            require_different_egress: false,
            block_failover: false,
            user_hint: None,
        }
    }

    /// 供 `auto_provider_policy::failover_safety_of` / `mid_turn_continuation_safety_of`
    /// 使用的 `networkScope` 提示字符串。
    pub(in crate::ws_chat_native) fn policy_scope_hint(&self) -> Option<&'static str> {
        if !self.is_network_fault {
            return None;
        }
        if self.block_failover {
            return Some(match self.scope {
                NetworkFaultScope::LocalOffline => "local_offline",
                _ => "correlated_egress_fault",
            });
        }
        if self.require_different_egress {
            return Some(match self.scope {
                NetworkFaultScope::ProxyDown => "proxy_down",
                _ => "egress_degraded",
            });
        }
        match self.scope {
            NetworkFaultScope::UpstreamOnly => Some("upstream_only"),
            NetworkFaultScope::TransportTransient => Some("transport_transient"),
            _ => None,
        }
    }
}

fn probe_cache() -> &'static SyncMutex<HashMap<String, (Instant, bool)>> {
    static CACHE: OnceLock<SyncMutex<HashMap<String, (Instant, bool)>>> = OnceLock::new();
    CACHE.get_or_init(|| SyncMutex::new(HashMap::new()))
}

fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1" | "[::1]"
    )
}

fn parse_host_port(raw_url: &str) -> Option<(String, u16)> {
    let parsed = url::Url::parse(raw_url.trim()).ok()?;
    let host = parsed.host_str()?.trim();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    Some((host.to_string(), port))
}

fn default_official_upstream(protocol: &str) -> Option<&'static str> {
    match protocol.trim().to_ascii_lowercase().as_str() {
        "claude" => Some("https://api.anthropic.com"),
        "codex" => Some("https://api.openai.com"),
        "gemini" => Some("https://generativelanguage.googleapis.com"),
        _ => None,
    }
}

/// 解析某条线路的实际出站目标（上游 URL、生效代理 URL 与归一化 `egress_key`）。
pub(in crate::ws_chat_native) async fn resolve_provider_egress(
    app: Option<&App>,
    protocol: &str,
    provider_row: &Value,
    explicit_upstream_url: Option<&str>,
) -> EgressTarget {
    let upstream_url = explicit_upstream_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            let base = provider_catalog_snapshot::provider_base_url(provider_row);
            let trimmed = base.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .or_else(|| default_official_upstream(protocol).map(ToOwned::to_owned));

    let binding = egress_plugin::parse_egress_binding(provider_row.get("egressBinding"))
        .ok()
        .flatten();
    let proxy_url = if let Some(ref b) = binding {
        crate::egress_runtime::resolve_egress_proxy_url(b)
            .await
            .ok()
            .filter(|s| !s.trim().is_empty())
    } else if let Some(raw_url) = upstream_url.as_deref() {
        if let Ok(parsed) = url::Url::parse(raw_url) {
            if is_loopback_host(parsed.host_str().unwrap_or("")) {
                None
            } else if let Some(app) = app {
                app.outbound
                    .proxy_for_url(&parsed)
                    .await
                    .ok()
                    .filter(|s| !s.trim().is_empty())
            } else {
                let env = outbound_proxy::env_from_process();
                outbound_proxy::resolve_proxy_config(&env, None)
                    .ok()
                    .and_then(|cfg| {
                        let resolved = outbound_proxy::proxy_of(&cfg, &parsed);
                        (!resolved.trim().is_empty()).then_some(resolved)
                    })
            }
        } else {
            None
        }
    } else {
        None
    };

    let binding_pair = binding
        .as_ref()
        .map(|b| (b.plugin_id.as_str(), b.profile_id.as_str()));
    let egress_key =
        normalize_egress_key(proxy_url.as_deref(), binding_pair, upstream_url.as_deref());
    EgressTarget {
        upstream_url,
        proxy_url,
        egress_key,
    }
}

/// 从 `provider_row` 同步推导粗粒度 `egress_key`（不触发外部插件启动或系统 proxy I/O，
/// 适合选线池同步快速过滤）。
pub(in crate::ws_chat_native) fn quick_egress_key(protocol: &str, provider_row: &Value) -> String {
    let base = provider_catalog_snapshot::provider_base_url(provider_row);
    let upstream_url = if !base.trim().is_empty() {
        Some(base)
    } else {
        default_official_upstream(protocol).map(ToOwned::to_owned)
    };
    if let Ok(Some(binding)) =
        egress_plugin::parse_egress_binding(provider_row.get("egressBinding"))
    {
        return normalize_egress_key(
            None,
            Some((binding.plugin_id.as_str(), binding.profile_id.as_str())),
            upstream_url.as_deref(),
        );
    }
    let env = outbound_proxy::env_from_process();
    let proxy_url = upstream_url.as_deref().and_then(|raw| {
        let parsed = url::Url::parse(raw).ok()?;
        if is_loopback_host(parsed.host_str().unwrap_or("")) {
            return None;
        }
        let cfg = outbound_proxy::resolve_proxy_config(&env, None).ok()?;
        let p = outbound_proxy::proxy_of(&cfg, &parsed);
        (!p.trim().is_empty()).then_some(p)
    });
    normalize_egress_key(proxy_url.as_deref(), None, upstream_url.as_deref())
}

async fn tcp_reachable(host: &str, port: u16, timeout: Duration) -> bool {
    let cacheable = !is_loopback_host(host);
    let cache_key = format!("{}:{port}", host.trim().to_ascii_lowercase());
    if cacheable {
        let now = Instant::now();
        if let Ok(guard) = probe_cache().lock() {
            if let Some((ts, ok)) = guard.get(&cache_key) {
                if now.saturating_duration_since(*ts) <= PROBE_CACHE_TTL {
                    return *ok;
                }
            }
        }
    }

    let ok = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
        .await
        .is_ok_and(|res| res.is_ok());

    if cacheable {
        if let Ok(mut guard) = probe_cache().lock() {
            if guard.len() >= PROBE_CACHE_MAX_ENTRIES {
                let now = Instant::now();
                guard.retain(|_, (ts, _)| now.saturating_duration_since(*ts) <= PROBE_CACHE_TTL);
                if guard.len() >= PROBE_CACHE_MAX_ENTRIES {
                    guard.clear();
                }
            }
            guard.insert(cache_key, (Instant::now(), ok));
        }
    }
    ok
}

/// 并发测试公共连通性对照端点，任一可达即说明本机仍有外网连接。
async fn internet_canary_reachable() -> bool {
    let (a, b) = tokio::join!(
        tcp_reachable(
            INTERNET_CANARIES[0].0,
            INTERNET_CANARIES[0].1,
            INTERNET_CANARY_TIMEOUT
        ),
        tcp_reachable(
            INTERNET_CANARIES[1].0,
            INTERNET_CANARIES[1].1,
            INTERNET_CANARY_TIMEOUT
        ),
    );
    a || b
}

/// 对单个出站目标做极轻量的 TCP 可达性预检（不发 HTTP 请求、不消耗 token）。
pub(in crate::ws_chat_native) async fn probe_target_reachable(
    target: &EgressTarget,
) -> TargetProbe {
    if let Some(proxy_url) = target.proxy_url.as_deref() {
        let Some((host, port)) = parse_host_port(proxy_url) else {
            return TargetProbe::ProxyUnreachable;
        };
        return if tcp_reachable(&host, port, PROXY_PROBE_TIMEOUT).await {
            TargetProbe::Reachable
        } else {
            TargetProbe::ProxyUnreachable
        };
    }
    if let Some(upstream_url) = target.upstream_url.as_deref() {
        let Some((host, port)) = parse_host_port(upstream_url) else {
            return TargetProbe::Unknown;
        };
        return if tcp_reachable(&host, port, UPSTREAM_PROBE_TIMEOUT).await {
            TargetProbe::Reachable
        } else {
            TargetProbe::UpstreamUnreachable
        };
    }
    TargetProbe::Unknown
}

/// 对一次失败执行网络故障域诊断 + 轻量预检，给出精确的防无效切换判定。
pub(in crate::ws_chat_native) async fn diagnose_network_failure(
    data_root: Option<&Path>,
    report: &FaultReport,
    target: &EgressTarget,
    now_ms: f64,
) -> NetworkDiagnosis {
    let initial_scope = route_health::classify_network_scope(report);
    if !initial_scope.is_network() {
        return NetworkDiagnosis::non_network(target.egress_key.clone());
    }

    // 本机独立环回服务（如本地 mock server / 本地 Ollama / Web2API）：
    // 连接失败只代表该本地端口服务不可用，绝不当成本机断网或共享代理故障。
    if is_loopback_egress_key(&target.egress_key) && target.proxy_url.is_none() {
        return NetworkDiagnosis {
            is_network_fault: true,
            scope: NetworkFaultScope::UpstreamOnly,
            egress_key: target.egress_key.clone(),
            should_retry_same_provider: false,
            require_different_egress: false,
            block_failover: false,
            user_hint: None,
        };
    }

    match initial_scope {
        NetworkFaultScope::LocalOffline => NetworkDiagnosis {
            is_network_fault: true,
            scope: NetworkFaultScope::LocalOffline,
            egress_key: target.egress_key.clone(),
            should_retry_same_provider: false,
            require_different_egress: false,
            block_failover: true,
            user_hint: Some(
                "检测到本机网络离线或无可用路由，已暂停自动切线以避免无效切换。".to_string(),
            ),
        },
        NetworkFaultScope::ProxyDown => NetworkDiagnosis {
            is_network_fault: true,
            scope: NetworkFaultScope::ProxyDown,
            egress_key: target.egress_key.clone(),
            should_retry_same_provider: false,
            require_different_egress: true,
            block_failover: false,
            user_hint: Some(format!(
                "检测到代理/出口通道（{}）不可达，将跳过共用该出口的线路，仅尝试其他可用出口。",
                target.egress_key
            )),
        },
        NetworkFaultScope::EgressDegraded => NetworkDiagnosis {
            is_network_fault: true,
            scope: NetworkFaultScope::EgressDegraded,
            egress_key: target.egress_key.clone(),
            should_retry_same_provider: false,
            require_different_egress: true,
            block_failover: false,
            user_hint: Some(format!(
                "检测到共享出口（{}）短时网络异常，将跳过同出口线路以避免连环切线。",
                target.egress_key
            )),
        },
        NetworkFaultScope::UpstreamOnly => NetworkDiagnosis {
            is_network_fault: true,
            scope: NetworkFaultScope::UpstreamOnly,
            egress_key: target.egress_key.clone(),
            should_retry_same_provider: false,
            require_different_egress: false,
            block_failover: false,
            user_hint: None,
        },
        NetworkFaultScope::TransportTransient => {
            // 若该出口本身已被关联熔断器标记为冷却，直接要求跨出口或中止。
            if route_health::evaluate_egress(data_root, &target.egress_key, now_ms).hard_blocked {
                return NetworkDiagnosis {
                    is_network_fault: true,
                    scope: NetworkFaultScope::EgressDegraded,
                    egress_key: target.egress_key.clone(),
                    should_retry_same_provider: false,
                    require_different_egress: true,
                    block_failover: false,
                    user_hint: Some(format!(
                        "共享出口（{}）正处于网络异常短冷却期，已跳过同出口切线。",
                        target.egress_key
                    )),
                };
            }

            // 根据是否走代理执行不同的轻量探活：
            match probe_target_reachable(target).await {
                TargetProbe::ProxyUnreachable => NetworkDiagnosis {
                    is_network_fault: true,
                    scope: NetworkFaultScope::ProxyDown,
                    egress_key: target.egress_key.clone(),
                    should_retry_same_provider: false,
                    require_different_egress: true,
                    block_failover: false,
                    user_hint: Some(format!(
                        "预检发现代理端口（{}）无法连接，已跳过同代理线路，仅在存在直连/其他出口时切线。",
                        target.egress_key
                    )),
                },
                TargetProbe::UpstreamUnreachable => {
                    // 直连上游连不上：通过公共对照端点区分「本机断网」与「单上游故障」。
                    if !internet_canary_reachable().await {
                        NetworkDiagnosis {
                            is_network_fault: true,
                            scope: NetworkFaultScope::LocalOffline,
                            egress_key: target.egress_key.clone(),
                            should_retry_same_provider: false,
                            require_different_egress: false,
                            block_failover: true,
                            user_hint: Some(
                                "预检检测到本机当前无法连接外网，已暂停自动切线并保护线路健康状态。"
                                    .to_string(),
                            ),
                        }
                    } else {
                        NetworkDiagnosis {
                            is_network_fault: true,
                            scope: NetworkFaultScope::UpstreamOnly,
                            egress_key: target.egress_key.clone(),
                            should_retry_same_provider: false,
                            require_different_egress: false,
                            block_failover: false,
                            user_hint: None,
                        }
                    }
                }
                TargetProbe::Reachable | TargetProbe::Unknown => {
                    // 代理或目标端口当前可连：属于瞬时连接抖动/超时，建议先原地短重试 1 次保住缓存。
                    NetworkDiagnosis {
                        is_network_fault: true,
                        scope: NetworkFaultScope::TransportTransient,
                        egress_key: target.egress_key.clone(),
                        should_retry_same_provider: true,
                        require_different_egress: false,
                        block_failover: false,
                        user_hint: None,
                    }
                }
            }
        }
        NetworkFaultScope::NotNetwork => NetworkDiagnosis::non_network(target.egress_key.clone()),
    }
}

/// 在真正切向候选线路前，校核该候选是否值得切换：
/// 1. 若需要跨出口（如代理挂了 / 关联熔断），拒绝与失败线路相同 `egress_key` 的候选；
/// 2. 若候选所属出口正在冷却中，拒绝该候选；
/// 3. 若本次失败是网络类故障，对非 loopback 候选做一次轻量 TCP 可达性预检，连不上直接跳过。
pub(in crate::ws_chat_native) async fn candidate_viable_for_network_failover(
    data_root: Option<&Path>,
    failed_egress_key: &str,
    candidate_target: &EgressTarget,
    is_network_fault: bool,
    require_different_egress: bool,
    now_ms: f64,
) -> bool {
    if require_different_egress && candidate_target.egress_key == failed_egress_key {
        return false;
    }
    if route_health::evaluate_egress(data_root, &candidate_target.egress_key, now_ms).hard_blocked {
        return false;
    }
    if is_network_fault && !is_loopback_egress_key(&candidate_target.egress_key) {
        if matches!(
            probe_target_reachable(candidate_target).await,
            TargetProbe::ProxyUnreachable | TargetProbe::UpstreamUnreachable
        ) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn closed_proxy_port_is_diagnosed_as_proxy_down_and_blocks_same_egress_candidate() {
        // 分配一个随即关闭的本地端口模拟挂掉的本地代理
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let proxy_url = format!("http://127.0.0.1:{closed_port}");
        let target = EgressTarget {
            upstream_url: Some("https://api.anthropic.com".to_string()),
            proxy_url: Some(proxy_url.clone()),
            egress_key: normalize_egress_key(
                Some(&proxy_url),
                None,
                Some("https://api.anthropic.com"),
            ),
        };
        let report = FaultReport {
            cli: "claude".to_string(),
            provider_id: "claude-a".to_string(),
            category: Some("network".to_string()),
            message: Some("error sending request: connection refused".to_string()),
            ..Default::default()
        };

        let diag = diagnose_network_failure(None, &report, &target, 1_760_000_000_000.0).await;
        assert!(diag.is_network_fault);
        assert_eq!(diag.scope, NetworkFaultScope::ProxyDown);
        assert!(diag.require_different_egress);
        assert!(!diag.block_failover);
        assert_eq!(diag.policy_scope_hint(), Some("proxy_down"));

        // 共用同一坏代理的候选必须被拒掉
        let same_proxy_candidate = EgressTarget {
            upstream_url: Some("https://api.openai.com".to_string()),
            proxy_url: Some(proxy_url),
            egress_key: target.egress_key.clone(),
        };
        assert!(
            !candidate_viable_for_network_failover(
                None,
                &target.egress_key,
                &same_proxy_candidate,
                true,
                true,
                1_760_000_000_000.0
            )
            .await
        );
    }

    #[tokio::test]
    async fn live_proxy_port_allows_same_provider_short_retry_and_candidate_viability() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = listener.local_addr().unwrap().port();
        let _accept = tokio::spawn(async move {
            loop {
                if listener.accept().await.is_err() {
                    break;
                }
            }
        });

        let proxy_url = format!("http://127.0.0.1:{live_port}");
        let target = EgressTarget {
            upstream_url: Some("https://api.anthropic.com".to_string()),
            proxy_url: Some(proxy_url.clone()),
            egress_key: normalize_egress_key(
                Some(&proxy_url),
                None,
                Some("https://api.anthropic.com"),
            ),
        };
        let report = FaultReport {
            cli: "claude".to_string(),
            provider_id: "claude-a".to_string(),
            category: Some("network".to_string()),
            message: Some("connection reset by peer".to_string()),
            ..Default::default()
        };

        let diag = diagnose_network_failure(None, &report, &target, 1_760_000_000_000.0).await;
        assert!(diag.is_network_fault);
        assert_eq!(diag.scope, NetworkFaultScope::TransportTransient);
        assert!(diag.should_retry_same_provider);
        assert!(!diag.require_different_egress);
        assert!(!diag.block_failover);
        assert!(
            candidate_viable_for_network_failover(
                None,
                &target.egress_key,
                &target,
                true,
                false,
                1_760_000_000_000.0
            )
            .await
        );
    }

    #[tokio::test]
    async fn loopback_upstream_without_proxy_is_isolated_as_upstream_only() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = listener.local_addr().unwrap().port();
        drop(listener);

        let url = format!("http://127.0.0.1:{closed_port}");
        let target = EgressTarget {
            upstream_url: Some(url.clone()),
            proxy_url: None,
            egress_key: normalize_egress_key(None, None, Some(&url)),
        };
        let report = FaultReport {
            cli: "claude".to_string(),
            provider_id: "local-mock".to_string(),
            category: Some("network".to_string()),
            message: Some("connection refused".to_string()),
            ..Default::default()
        };

        let diag = diagnose_network_failure(None, &report, &target, 1_760_000_000_000.0).await;
        assert!(diag.is_network_fault);
        assert_eq!(diag.scope, NetworkFaultScope::UpstreamOnly);
        assert!(!diag.block_failover);
        assert!(!diag.require_different_egress);
    }

    #[tokio::test]
    async fn proxy_down_allows_switching_to_reachable_different_egress_candidate() {
        let closed = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let closed_port = closed.local_addr().unwrap().port();
        drop(closed);

        let live = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live_port = live.local_addr().unwrap().port();
        let _accept = tokio::spawn(async move {
            loop {
                if live.accept().await.is_err() {
                    break;
                }
            }
        });

        let bad_proxy = format!("http://127.0.0.1:{closed_port}");
        let good_proxy = format!("http://127.0.0.1:{live_port}");
        let failed_ek = normalize_egress_key(Some(&bad_proxy), None, None);
        let good_candidate = EgressTarget {
            upstream_url: Some("https://api.example.com".to_string()),
            proxy_url: Some(good_proxy.clone()),
            egress_key: normalize_egress_key(Some(&good_proxy), None, None),
        };
        assert_ne!(failed_ek, good_candidate.egress_key);
        assert!(
            candidate_viable_for_network_failover(
                None,
                &failed_ek,
                &good_candidate,
                true,
                true,
                1_760_000_000_000.0
            )
            .await
        );
    }
}
