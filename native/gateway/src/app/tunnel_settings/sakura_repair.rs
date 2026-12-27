//! SakuraLauncher 3.x uses NatfrpService over a user-local Unix socket.
//! Resolve the public endpoint first. The account can include other computers,
//! and several tunnels can point to the same local HTTP port.
use super::{id_text, sakura_launcher, sakura_launcher_app};
use axum::http::uri::PathAndQuery;
use serde_json::Value;
use std::{path::Path, time::Duration};
use tokio::time::timeout;
use tonic::{
    client::Grpc,
    transport::{Channel, Endpoint},
    Request, Streaming,
};
use tonic_prost::ProstCodec;

const NO_TARGET: &str = "无法唯一匹配监控地址和樱花隧道，已跳过重启";
const NO_LOCAL: &str = "未找到本机启用的对应樱花隧道，已跳过重启";
const NO_LAUNCHER: &str = "无法连接本机 SakuraLauncher 单隧道控制接口";
const API_ERROR: &str = "无法核对樱花隧道绑定，已跳过重启";
type Result<T> = std::result::Result<T, &'static str>;

// Only the fields used by StreamTunnels and UpdateTunnel in grpc_service.proto.
// Update (2) toggles local enablement. Edit (5) would change server configuration.
#[derive(Clone, PartialEq, prost::Message)]
struct Empty {}

#[derive(Clone, PartialEq, prost::Message)]
struct Tunnel {
    #[prost(int32, tag = "1")]
    id: i32,
    #[prost(string, tag = "4")]
    kind: String,
    #[prost(bool, tag = "8")]
    enabled: bool,
    #[prost(int32, tag = "9")]
    state: i32,
    #[prost(int32, tag = "11")]
    local_port: i32,
    #[prost(string, tag = "12")]
    remote: String,
}

#[derive(Clone, PartialEq, prost::Message)]
struct Update {
    #[prost(int32, tag = "1")]
    action: i32,
    #[prost(message, optional, tag = "2")]
    tunnel: Option<Tunnel>,
}

struct Target {
    id: i32,
    name: String,
    remote: u16,
    local: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalMode {
    RestartEnabled,
    ReenableAutoClosed,
}

fn resolve(
    host: &str,
    remote: u16,
    local: u16,
    tunnels: &Value,
    routing: &Value,
) -> Result<Target> {
    let mut candidates = tunnels.as_array().ok_or(NO_TARGET)?.iter().filter(|t| {
        if t["type"] != "tcp"
            || id_text(&t["remote"]) != remote.to_string()
            || id_text(&t["local_port"]) != local.to_string()
        {
            return false;
        }
        if host.ends_with(".nyat.app") {
            let Some(domain) = routing["domain"].as_str() else {
                return false;
            };
            routing["records"].as_array().is_some_and(|records| {
                records.iter().any(|r| {
                    let Some(rr) = r["rr"].as_str() else {
                        return false;
                    };
                    let name = if rr == "@" {
                        domain.to_owned()
                    } else {
                        format!("{rr}.{domain}")
                    };
                    r["type"] == "CNAME"
                        && r["tunnel"] == t["id"]
                        && name.eq_ignore_ascii_case(host)
                })
            })
        } else {
            routing[id_text(&t["node"])]["host"]
                .as_str()
                .is_some_and(|h| h.eq_ignore_ascii_case(host))
        }
    });
    let matched = candidates.next().ok_or(NO_TARGET)?;
    let id = id_text(&matched["id"])
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or(NO_TARGET)?;
    if candidates.next().is_some() {
        return Err(NO_TARGET);
    }
    let name = matched["name"].as_str().unwrap_or_default().to_owned();
    Ok(Target {
        id,
        name,
        remote,
        local,
    })
}

async fn target(home: &Path, pc: &Value) -> Result<Target> {
    let url = url::Url::parse(pc["url"].as_str().ok_or(NO_TARGET)?).map_err(|_| NO_TARGET)?;
    let host = url.domain().ok_or(NO_TARGET)?;
    let port = url.port_or_known_default().ok_or(NO_TARGET)?;
    let local = id_text(&pc["port"]).parse().map_err(|_| NO_TARGET)?;
    let token = match pc["authtoken"].as_str().filter(|s| !s.is_empty()) {
        Some(token) => token.to_owned(),
        None => sakura_launcher::read_launcher_token_bounded(
            sakura_launcher::default_config_path(home),
            sakura_launcher::DEFAULT_FS_PROBE_TIMEOUT,
        )
        .await
        .ok_or(API_ERROR)?,
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("multicc")
        .build()
        .map_err(|_| API_ERROR)?;
    let fetch = |endpoint: &str| {
        let req = client
            .get(format!("https://api.natfrp.com/v4/{endpoint}"))
            .bearer_auth(&token);
        async move { req.send().await?.error_for_status()?.json::<Value>().await }
    };
    let route = if host.ends_with(".nyat.app") {
        "domain/get"
    } else {
        "nodes"
    };
    let (tunnels, routing) =
        tokio::try_join!(fetch("tunnels"), fetch(route)).map_err(|_| API_ERROR)?;
    resolve(host, port, local, &tunnels, &routing)
}

type Client = Grpc<Channel>;

async fn connect(home: &Path) -> Result<Client> {
    let socket = home.join("Library/Group Containers/com.natfrp/Library/Caches/l.sock");
    let channel = Endpoint::from_shared(format!("unix://{}", socket.display()))
        .map_err(|_| NO_LAUNCHER)?
        .connect_timeout(Duration::from_secs(2))
        .connect()
        .await
        .map_err(|_| NO_LAUNCHER)?;
    Ok(Grpc::new(channel))
}

async fn events(client: &mut Client) -> Result<Streaming<Update>> {
    client.ready().await.map_err(|_| NO_LAUNCHER)?;
    let path = PathAndQuery::from_static("/NatfrpService/StreamTunnels");
    client
        .server_streaming(Request::new(Empty {}), path, ProstCodec::default())
        .await
        .map(|r| r.into_inner())
        .map_err(|_| NO_LAUNCHER)
}

async fn wait_for(
    stream: &mut Streaming<Update>,
    id: i32,
    accepts: impl Fn(&Tunnel) -> bool,
) -> Result<Tunnel> {
    while let Some(update) = stream.message().await.map_err(|_| NO_LAUNCHER)? {
        if let Some(t) = update.tunnel {
            if t.id == id && matches!(update.action, 1 | 2) && accepts(&t) {
                return Ok(t);
            }
        }
    }
    Err(NO_LOCAL)
}

async fn set_enabled(client: &mut Client, id: i32, enabled: bool) -> Result<()> {
    let request = Update {
        action: 2,
        tunnel: Some(Tunnel {
            id,
            enabled,
            ..Default::default()
        }),
    };
    let path = PathAndQuery::from_static("/NatfrpService/UpdateTunnel");
    client.ready().await.map_err(|_| NO_LAUNCHER)?;
    let _: tonic::Response<Update> = client
        .unary(Request::new(request), path, ProstCodec::default())
        .await
        .map_err(|_| "启动器拒绝了单隧道操作")?;
    Ok(())
}

fn check_local(t: &Tunnel, target: &Target, auto_closed: bool) -> Result<LocalMode> {
    if t.id != target.id
        || t.kind != "tcp"
        || t.local_port != i32::from(target.local)
        || t.remote != target.remote.to_string()
    {
        return Err(NO_LOCAL);
    }
    if t.enabled && matches!(t.state, 2 | 4) {
        return Ok(LocalMode::RestartEnabled);
    }
    if !t.enabled && matches!(t.state, 0 | 4) && auto_closed {
        return Ok(LocalMode::ReenableAutoClosed);
    }
    Err(NO_LOCAL)
}

async fn inspect(home: &Path, target: &Target) -> Result<(Client, Streaming<Update>, LocalMode)> {
    let mut client = connect(home).await?;
    let mut stream = events(&mut client).await?;
    let t = wait_for(&mut stream, target.id, |_| true).await?;
    let auto_closed = if !t.enabled && matches!(t.state, 0 | 4) && !target.name.is_empty() {
        sakura_launcher::was_tunnel_auto_closed_bounded(
            sakura_launcher::default_log_dir(home),
            target.name.clone(),
            sakura_launcher::DEFAULT_FS_PROBE_TIMEOUT,
        )
        .await
    } else {
        false
    };
    let mode = check_local(&t, target, auto_closed)?;
    Ok((client, stream, mode))
}

async fn cycle(mut client: Client, mut stream: Streaming<Update>, id: i32) -> Result<String> {
    // Always try to restore enablement, even if the terminal stop event was missed.
    let stopped = timeout(Duration::from_secs(5), async {
        set_enabled(&mut client, id, false).await?;
        wait_for(&mut stream, id, |t| !t.enabled && t.state == 0).await
    })
    .await;
    let started = timeout(Duration::from_secs(12), async {
        set_enabled(&mut client, id, true).await?;
        wait_for(&mut stream, id, |t| t.enabled && t.state == 2).await
    })
    .await;
    if !matches!(started, Ok(Ok(_))) {
        return Err("未确认目标隧道恢复运行，请检查 SakuraLauncher");
    }
    if !matches!(stopped, Ok(Ok(_))) {
        return Err("目标隧道已运行，但未确认停止事件");
    }
    Ok(format!("已单独重启樱花隧道 {id}，等待公网复检"))
}

async fn reenable(mut client: Client, mut stream: Streaming<Update>, id: i32) -> Result<String> {
    let started = timeout(Duration::from_secs(12), async {
        set_enabled(&mut client, id, true).await?;
        wait_for(&mut stream, id, |t| t.enabled && t.state == 2).await
    })
    .await;
    if !matches!(started, Ok(Ok(_))) {
        return Err("未确认目标隧道恢复运行，请检查 SakuraLauncher");
    }
    Ok(format!(
        "检测到樱花隧道 {id} 被启动器自动关闭，已重新开启并等待公网复检"
    ))
}

pub(super) async fn restart(home: &Path, pc: &Value) -> Result<String> {
    if sakura_launcher_app(home, pc["startCmd"].as_str()).is_none() {
        return Err(NO_LAUNCHER);
    }
    let target = target(home, pc).await?;
    let (client, stream, mode) = timeout(Duration::from_secs(6), inspect(home, &target))
        .await
        .map_err(|_| NO_LOCAL)??;
    // A disconnected HTTP caller must not strand a stopped tunnel.
    let task = match mode {
        LocalMode::RestartEnabled => tokio::spawn(cycle(client, stream, target.id)),
        LocalMode::ReenableAutoClosed => tokio::spawn(reenable(client, stream, target.id)),
    };
    task.await.map_err(|_| NO_LAUNCHER)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_binding_and_local_enablement_are_required() {
        let records =
            json!({"domain":"test.nyat.app","records":[{"rr":"web","type":"CNAME","tunnel":42}]});
        let web =
            json!({"id":42,"name":"multicc","type":"tcp","node":14,"remote":"21169","local_port":3000});
        let tunnels = json!([{"id":9,"name":"other","type":"tcp","remote":"21169","local_port":3000},
            {"id":8,"name":"ssh","type":"tcp","node":14,"remote":"13137","local_port":8388},web]);
        let host = "web.test.nyat.app";
        let target = resolve(host, 21169, 3000, &tunnels, &records).unwrap();
        assert_eq!(target.id, 42);
        assert_eq!(target.name, "multicc");
        assert!(resolve(host, 21169, 3000, &json!([web, web]), &records).is_err());
        assert!(resolve("other.test.nyat.app", 21169, 3000, &tunnels, &records).is_err());
        assert!(resolve(host, 13137, 8388, &tunnels, &records).is_err());
        assert_eq!(
            resolve(
                "node.example",
                21169,
                3000,
                &tunnels,
                &json!({"14":{"host":"node.example"}})
            )
            .unwrap()
            .id,
            42
        );
        let mut local = Tunnel {
            id: 42,
            enabled: true,
            state: 2,
            local_port: 3000,
            kind: "tcp".into(),
            remote: "21169".into(),
        };
        assert_eq!(
            check_local(&local, &target, false).unwrap(),
            LocalMode::RestartEnabled
        );
        local.enabled = false;
        local.state = 0;
        assert!(check_local(&local, &target, false).is_err());
        assert_eq!(
            check_local(&local, &target, true).unwrap(),
            LocalMode::ReenableAutoClosed
        );
        local.enabled = true;
        local.state = 2;
        local.id = 8;
        assert!(check_local(&local, &target, true).is_err());
    }

    #[tokio::test]
    #[ignore = "read-only check against the local SakuraLauncher and account"]
    async fn live_read_only_binding() {
        let home = std::env::var_os("HOME").unwrap();
        let home = Path::new(&home);
        let cfg =
            super::super::read_config(&home.join(".multicc-data/tunnel-config.json")).unwrap();
        let t = target(home, &cfg["sakurafrp"]).await.unwrap();
        timeout(Duration::from_secs(5), inspect(home, &t))
            .await
            .unwrap()
            .unwrap();
        println!("local enabled tunnel {} matches the monitored URL", t.id);
    }
    #[tokio::test]
    async fn cycle_only_toggles_the_matched_id() {
        use axum::{body::Body, http::Response};
        use http_body_util::BodyExt;
        use hyper::service::service_fn;
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use prost::Message;

        fn frame(update: &Update) -> Vec<u8> {
            let mut data = vec![0];
            data.extend((update.encoded_len() as u32).to_be_bytes());
            update.encode(&mut data).unwrap();
            data
        }

        let (server, client) = tokio::io::duplex(8192);
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let mock = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
            let tx = tx.clone();
            async move {
                let bytes = match req.uri().path() {
                    "/NatfrpService/StreamTunnels" => {
                        let mut data = vec![];
                        // Unrelated tunnel state changes must never count as confirmation.
                        for (id, enabled) in [(8, false), (42, false), (8, true), (42, true)] {
                            data.extend(frame(&Update {
                                action: 2,
                                tunnel: Some(Tunnel {
                                    id,
                                    enabled,
                                    state: if enabled { 2 } else { 0 },
                                    ..Default::default()
                                }),
                            }));
                        }
                        data
                    }
                    "/NatfrpService/UpdateTunnel" => {
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let update = Update::decode(&body[5..]).unwrap();
                        let t = update.tunnel.as_ref().unwrap();
                        tx.send((update.action, t.id, t.enabled)).unwrap();
                        frame(&update)
                    }
                    _ => panic!("unexpected RPC"),
                };
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .header("content-type", "application/grpc")
                        .header("grpc-status", "0")
                        .body(Body::from(bytes))
                        .unwrap(),
                )
            }
        });
        tokio::spawn(
            hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(server), mock),
        );
        let mut client = Some(client);
        let channel = Endpoint::from_static("http://localhost")
            .connect_with_connector(tower::service_fn(move |_| {
                let client = client.take().unwrap();
                async move { Ok::<_, std::io::Error>(TokioIo::new(client)) }
            }))
            .await
            .unwrap();
        let mut client = Grpc::new(channel);
        let stream = events(&mut client).await.unwrap();
        cycle(client, stream, 42).await.unwrap();
        assert_eq!(requests.try_recv().unwrap(), (2, 42, false));
        assert_eq!(requests.try_recv().unwrap(), (2, 42, true));
        assert!(requests.try_recv().is_err());
    }

    #[tokio::test]
    async fn reenable_only_turns_on_the_auto_closed_id() {
        use axum::{body::Body, http::Response};
        use http_body_util::BodyExt;
        use hyper::service::service_fn;
        use hyper_util::rt::{TokioExecutor, TokioIo};
        use prost::Message;

        fn frame(update: &Update) -> Vec<u8> {
            let mut data = vec![0];
            data.extend((update.encoded_len() as u32).to_be_bytes());
            update.encode(&mut data).unwrap();
            data
        }

        let (server, client) = tokio::io::duplex(8192);
        let (tx, mut requests) = tokio::sync::mpsc::unbounded_channel();
        let mock = service_fn(move |req: hyper::Request<hyper::body::Incoming>| {
            let tx = tx.clone();
            async move {
                let bytes = match req.uri().path() {
                    "/NatfrpService/StreamTunnels" => {
                        let mut data = vec![];
                        for (id, enabled) in [(8, true), (42, true)] {
                            data.extend(frame(&Update {
                                action: 2,
                                tunnel: Some(Tunnel {
                                    id,
                                    enabled,
                                    state: 2,
                                    ..Default::default()
                                }),
                            }));
                        }
                        data
                    }
                    "/NatfrpService/UpdateTunnel" => {
                        let body = req.into_body().collect().await.unwrap().to_bytes();
                        let update = Update::decode(&body[5..]).unwrap();
                        let t = update.tunnel.as_ref().unwrap();
                        tx.send((update.action, t.id, t.enabled)).unwrap();
                        frame(&update)
                    }
                    _ => panic!("unexpected RPC"),
                };
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .header("content-type", "application/grpc")
                        .header("grpc-status", "0")
                        .body(Body::from(bytes))
                        .unwrap(),
                )
            }
        });
        tokio::spawn(
            hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(server), mock),
        );
        let mut client = Some(client);
        let channel = Endpoint::from_static("http://localhost")
            .connect_with_connector(tower::service_fn(move |_| {
                let client = client.take().unwrap();
                async move { Ok::<_, std::io::Error>(TokioIo::new(client)) }
            }))
            .await
            .unwrap();
        let mut client = Grpc::new(channel);
        let stream = events(&mut client).await.unwrap();
        let msg = reenable(client, stream, 42).await.unwrap();
        assert!(msg.contains("自动关闭"));
        assert_eq!(requests.try_recv().unwrap(), (2, 42, true));
        assert!(requests.try_recv().is_err());
    }
}
