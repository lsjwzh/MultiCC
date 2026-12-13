//! Borrowed-CLI (借道) relay reachability probe.
//!
//! A relay turn only learns its tunnel is gone at the moment it needs it, and
//! a tunnel that flaps leaves nothing behind once the turn has failed. This
//! loop turns reachability into a continuous series instead: every configured
//! relay host is dialled on a fixed interval and the result is appended to the
//! relay log as `tunnel_probe`, so "was the hop up at 07:12" is answerable
//! afterwards without reproducing the failure.
//!
//! The probe stops at the TCP (and, for `https`/`wss`, TLS) handshake. It never
//! sends the share token or opens a relay turn: reachability is a property of
//! the hop, and a probe must not consume remote CLI quota or appear as a turn.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use multicc_core::{provider_catalog_snapshot, provider_registry, relay_observability};
use serde_json::{json, Value};
use tokio::net::TcpStream;

use super::App;

const BOOT_DELAY: Duration = Duration::from_secs(20);
const DEFAULT_INTERVAL_SECS: u64 = 30;
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// A host list this long means a misparse; probing it would be the bug.
const MAX_HOSTS: usize = 32;

/// One relay endpoint worth probing, keyed by `host:port`.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Endpoint {
    /// Formatted host:port label (`[v6]:port` for IPv6).
    label: String,
    /// Bare hostname or IP without IPv6 brackets, for `connect` and TLS SNI.
    connect_host: String,
    port: u16,
    tls: bool,
}

/// Collect the relay hosts this machine borrows through: every `agy` remote
/// account plus every provider whose base URL points at a `*-proxy` relay
/// mount (covering both Claude `env` and Codex TOML `base_url` / `proxyTarget`).
/// Only the host survives — never the path, which carries account ids.
fn endpoints(data_root: &Path, home_dir: &Path) -> Vec<Endpoint> {
    let mut found: BTreeMap<String, Endpoint> = BTreeMap::new();
    let mut add = |raw: &str| {
        let Ok(url) = url::Url::parse(raw.trim()) else {
            return;
        };
        let tls = match url.scheme() {
            "https" | "wss" => true,
            "http" | "ws" => false,
            _ => return,
        };
        let (Some(url_host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return;
        };
        let connect_host = url_host.trim_matches(['[', ']']);
        // A loopback relay is not a tunnel; probing it proves nothing and would
        // log a healthy host that never fails.
        if connect_host.eq_ignore_ascii_case("localhost")
            || connect_host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
        {
            return;
        }
        let label = format!("{url_host}:{port}");
        found.entry(label.clone()).or_insert(Endpoint {
            label,
            connect_host: connect_host.to_owned(),
            port,
            tls,
        });
    };

    for account in multicc_core::agy_accounts::list_accounts(home_dir) {
        if let Some(base) = account["remote"]["relayBaseUrl"].as_str() {
            add(base);
        }
    }

    let providers = multicc_core::provider_store::read(&data_root.join("providers.json"))
        .ok()
        .flatten()
        .unwrap_or_else(|| json!([]));
    let records = providers
        .get("providers")
        .filter(|value| value.is_array())
        .unwrap_or(&providers);
    for record in records.as_array().into_iter().flatten() {
        let base = provider_catalog_snapshot::provider_base_url(record);
        if !base.is_empty()
            && provider_registry::relay_route_from_base_url(Some(&json!(base))).is_some()
        {
            add(&base);
        }
        let parsed_cfg;
        let cfg = match record.get("settingsConfig") {
            Some(Value::String(raw)) => {
                parsed_cfg = serde_json::from_str::<Value>(raw).ok();
                parsed_cfg.as_ref()
            }
            other => other,
        };
        if let Some(env) = cfg.and_then(|c| c["env"].as_object()) {
            for value in env.values().filter_map(Value::as_str) {
                // `/claude-proxy/`, `/codex-proxy/`, `/agy-proxy/` are the
                // relay mounts a borrowed provider is wired to.
                if value.contains("-proxy/") {
                    add(value);
                }
            }
        }
    }

    found.into_values().take(MAX_HOSTS).collect()
}

/// Dial one endpoint and append the outcome. Returns nothing: a probe result
/// is evidence for later, never a signal this process acts on.
async fn probe(endpoint: &Endpoint) {
    let started = tokio::time::Instant::now();
    let dialled = tokio::time::timeout(
        PROBE_TIMEOUT,
        TcpStream::connect((endpoint.connect_host.as_str(), endpoint.port)),
    )
    .await;
    let tcp_ms = started.elapsed().as_secs_f64() * 1000.0;
    let record = |phase: &str,
                  peer: Option<String>,
                  via: Option<&str>,
                  tls_ms: Option<f64>,
                  error: Option<String>| {
        relay_observability::log(
            "tunnel_probe",
            &[
                ("host", json!(endpoint.label)),
                ("phase", json!(phase)),
                ("ok", json!(phase == "ok")),
                ("peer", peer.map_or(Value::Null, Value::String)),
                ("via", via.map_or(Value::Null, |text| json!(text))),
                ("tcpMs", relay_observability::round_ms(tcp_ms)),
                (
                    "tlsMs",
                    tls_ms.map_or(Value::Null, relay_observability::round_ms),
                ),
                (
                    "totalMs",
                    relay_observability::round_ms(started.elapsed().as_secs_f64() * 1000.0),
                ),
                ("error", error.map_or(Value::Null, Value::String)),
            ],
        );
    };

    let tcp = match dialled {
        Err(_) => {
            return record(
                "tcp_timeout",
                None,
                None,
                None,
                Some("connect timed out".into()),
            )
        }
        Ok(Err(err)) => return record("tcp_error", None, None, None, Some(err.to_string())),
        Ok(Ok(tcp)) => tcp,
    };
    let peer_addr = tcp.peer_addr().ok();
    let peer = peer_addr.map(|addr| addr.to_string());
    let via = relay_observability::via_label(tcp.local_addr().ok(), peer_addr);
    if !endpoint.tls {
        return record("ok", peer, Some(via), None, None);
    }

    let tls_started = tokio::time::Instant::now();
    let handshake = tokio::time::timeout(
        PROBE_TIMEOUT,
        crate::ws_tls::connect(tcp, &endpoint.connect_host),
    )
    .await;
    let tls_ms = Some(tls_started.elapsed().as_secs_f64() * 1000.0);
    match handshake {
        Err(_) => record(
            "tls_timeout",
            peer,
            Some(via),
            tls_ms,
            Some("handshake timed out".into()),
        ),
        Ok(Err(reason)) => record(
            "tls_error",
            peer,
            Some(via),
            tls_ms,
            Some(reason.to_string()),
        ),
        Ok(Ok(_)) => record("ok", peer, Some(via), tls_ms, None),
    }
}

/// Probe every configured relay host on a fixed interval (default every 30s,
/// boot +20s). Disabled with `MULTICC_RELAY_PROBE_DISABLED`.
pub async fn run_relay_probe_loop(app: Arc<App>) {
    if std::env::var("MULTICC_RELAY_PROBE_DISABLED")
        .ok()
        .is_some_and(|value| multicc_core::network_policy::env_enabled(&value))
    {
        return;
    }
    let interval_secs = std::env::var("MULTICC_RELAY_PROBE_INTERVAL_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|secs| (10..=3600).contains(secs))
        .unwrap_or(DEFAULT_INTERVAL_SECS);

    tokio::time::sleep(BOOT_DELAY).await;
    let mut ticker = tokio::time::interval(Duration::from_secs(interval_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let data_root = app.data_root.clone();
        let home_dir = app.home_dir.clone();
        // Reading both stores touches the filesystem, so it stays off the
        // runtime's worker threads.
        let Ok(targets) =
            tokio::task::spawn_blocking(move || endpoints(&data_root, &home_dir)).await
        else {
            continue;
        };
        // One slow host must not delay the rest: a dead tunnel costs the full
        // timeout, and serialising them would stretch a round past its tick.
        futures_util::future::join_all(targets.iter().map(probe)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-relay-probe-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn collects_claude_codex_toml_and_agy_relays_while_skipping_local_and_direct_hosts() {
        let root = temp_root("collect");
        let agy_dir = root.join(".multicc/official-accounts/agy");
        fs::create_dir_all(&agy_dir).unwrap();
        // Borrowed agy account over relay: included.
        fs::write(
            agy_dir.join("64873997911649a9.json"),
            json!({
                "label": "MacPro agy",
                "kind": "remote",
                "remote": {
                    "transport": "relay",
                    "fileMode": "remote-mcp",
                    "hostAccountId": "91ed94128ec35362",
                    "relayBaseUrl": "https://ai.r725091.nyat.app:21169/agy-proxy/91ed94128ec35362",
                    "relayAuthToken": "mcr1.redacted.secret"
                }
            })
            .to_string(),
        )
        .unwrap();
        // SSH-only remote agy account: no relayBaseUrl, skipped.
        fs::write(
            agy_dir.join("008c8b7ced2cdeb9.json"),
            json!({
                "label": "SSH agy",
                "kind": "remote",
                "remote": {
                    "transport": "ssh",
                    "sshTarget": "user@example.test"
                }
            })
            .to_string(),
        )
        .unwrap();

        fs::write(
            root.join("providers.json"),
            json!({"providers": [
                {
                    "appType": "claude",
                    "settingsConfig": {"env": {
                        "ANTHROPIC_BASE_URL": "https://45.62.121.124:3000/claude-proxy/acct/remote"
                    }}
                },
                // Codex borrowed providers store base_url inside TOML `config`, not `env`.
                {
                    "appType": "codex",
                    "settingsConfig": {
                        "config": "model_provider = \"relay\"\n[model_providers.relay]\nbase_url = \"https://340xn42756.qicp.vip/codex-proxy/acct\"\n"
                    }
                },
                // Direct vendor APIs are not relay hops.
                {
                    "appType": "claude",
                    "settingsConfig": {"env": {"ANTHROPIC_BASE_URL": "https://api.deepseek.com"}}
                },
                // Loopback relays (IPv4, hostname, IPv6) are not tunnels.
                {
                    "appType": "claude",
                    "settingsConfig": {"env": {
                        "ANTHROPIC_BASE_URL": "http://127.0.0.1:3000/claude-proxy/acct/remote"
                    }}
                },
                {
                    "appType": "claude",
                    "settingsConfig": {"env": {
                        "ANTHROPIC_BASE_URL": "http://[::1]:3000/claude-proxy/acct/remote"
                    }}
                }
            ]})
            .to_string(),
        )
        .unwrap();

        let hosts: Vec<String> = endpoints(&root, &root)
            .into_iter()
            .map(|e| e.label)
            .collect();
        assert_eq!(
            hosts,
            vec![
                "340xn42756.qicp.vip:443".to_string(),
                "45.62.121.124:3000".to_string(),
                "ai.r725091.nyat.app:21169".to_string(),
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dedupes_one_host_shared_by_many_providers() {
        let root = temp_root("dedupe");
        let shared = "https://ai.r725091.nyat.app:21169";
        fs::write(
            root.join("providers.json"),
            json!({"providers": [
                {
                    "appType": "claude",
                    "settingsConfig": {"env": {
                        "ANTHROPIC_BASE_URL": format!("{shared}/claude-proxy/one/remote")
                    }}
                },
                {
                    "appType": "codex",
                    "settingsConfig": {
                        "config": format!("base_url = \"{shared}/codex-proxy/two\"\n")
                    }
                }
            ]})
            .to_string(),
        )
        .unwrap();
        let found = endpoints(&root, &root);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "ai.r725091.nyat.app:21169");
        assert_eq!(found[0].connect_host, "ai.r725091.nyat.app");
        assert_eq!(found[0].port, 21169);
        assert!(found[0].tls);
        let _ = fs::remove_dir_all(&root);
    }
}
