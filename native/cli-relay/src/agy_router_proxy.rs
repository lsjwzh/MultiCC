//! Turn-scoped, loopback-only Router proxy for SSH reverse forwarding.
use std::{
    net::SocketAddr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{header::CONTENT_TYPE, HeaderMap, StatusCode},
    response::Response,
    routing::post,
    Router,
};
use multicc_cli_bridges::router_mcp::{loopback_endpoint, CAPABILITY_HEADER, TOOL_PATH};
use multicc_relay_transport::cli_relay_client::LocalRouterConfig;
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Clone)]
struct ProxyState {
    token: String,
    upstream: String,
    capability: String,
    client: reqwest::Client,
    active: Arc<AtomicBool>,
}

pub struct RouterProxy {
    pub addr: SocketAddr,
    pub token: String,
    pub config: LocalRouterConfig,
    task: JoinHandle<()>,
    active: Arc<AtomicBool>,
}
impl Drop for RouterProxy {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.task.abort();
    }
}

pub async fn start(config: LocalRouterConfig) -> Result<RouterProxy, String> {
    let endpoint = loopback_endpoint(&config.base_url).ok_or("无效的本地 Router 地址")?;
    let token = crate::host_exec::generate_token()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(21660))
        .build()
        .map_err(|e| format!("创建 Router 代理失败: {e}"))?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("启动 Router 代理失败: {e}"))?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let active = Arc::new(AtomicBool::new(true));
    let state = Arc::new(ProxyState {
        token: token.clone(),
        upstream: format!("http://{endpoint}"),
        capability: config.capability.clone(),
        client,
        active: active.clone(),
    });
    let app = Router::new()
        .route("/api/internal/router-tools/{tool}", post(forward))
        .with_state(state);
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(RouterProxy {
        addr,
        token,
        config,
        task,
        active,
    })
}

async fn forward(
    State(state): State<Arc<ProxyState>>,
    Path(tool): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let valid = headers
        .get(CAPABILITY_HEADER)
        .map(|v| v.as_bytes())
        .is_some_and(|supplied| {
            let expected = state.token.as_bytes();
            supplied.len() == expected.len()
                && supplied
                    .iter()
                    .zip(expected)
                    .fold(0u8, |x, (a, b)| x | (a ^ b))
                    == 0
        });
    if !valid || !state.active.load(Ordering::Acquire) {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Body::empty())
            .unwrap();
    }
    if !crate::cli_relay_bridge::is_valid_router_tool_name(&tool) {
        return Response::builder()
            .status(StatusCode::BAD_REQUEST)
            .body(Body::empty())
            .unwrap();
    }
    // `RouterProxy` runs on the Client user's local loopback (`127.0.0.1`) and
    // forwards reverse-tunneled `multicc_router` calls to the Client's own
    // Gateway (`state.upstream`), never to the remote/donor host's desktop.
    let result = state
        .client
        .post(format!("{}{TOOL_PATH}{tool}", state.upstream))
        .header(CAPABILITY_HEADER, &state.capability)
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await;
    match result {
        Ok(response) => {
            let mut builder = Response::builder().status(response.status());
            if let Some(content_type) = response.headers().get(CONTENT_TYPE) {
                builder = builder.header(CONTENT_TYPE, content_type);
            }
            builder
                .body(Body::from_stream(response.bytes_stream()))
                .unwrap()
        }
        Err(_) => Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"ok":false,"code":"router_unavailable","error":"本地 Router 连接失败"}"#,
            ))
            .unwrap(),
    }
}

// Both tests spawn `sh -c`, `curl`, and the ssh bootstrap, which exist only on unix.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::{http::HeaderMap, routing::post};
    use serde_json::json;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn proxy_authenticates_and_streams_without_exposing_local_capability() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let app = Router::new().route(
            "/api/internal/router-tools/{tool}",
            post(
                move |Path(tool): Path<String>, headers: HeaderMap, body: Bytes| {
                    let tx = tx.clone();
                    async move {
                        tx.send((
                            tool,
                            headers
                                .get(CAPABILITY_HEADER)
                                .unwrap()
                                .to_str()
                                .unwrap()
                                .to_owned(),
                            body,
                        ))
                        .unwrap();
                        Response::builder()
                            .status(StatusCode::ACCEPTED)
                            .header(CONTENT_TYPE, "application/x-ndjson")
                            .body(Body::from(
                                "{\"type\":\"progress\"}\n{\"type\":\"result\"}\n",
                            ))
                            .unwrap()
                    }
                },
            ),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let upstream = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let config = LocalRouterConfig {
            approved_question_id: String::new(),
            base_url: format!("http://{addr}"),
            capability: "actual-secret-capability".into(),
            session_id: "session".into(),
            turn_id: "turn".into(),
            origin_dispatch_id: String::new(),
            image_bridge: String::new(),
        };
        let proxy = start(config).await.unwrap();
        assert_ne!(proxy.token, "actual-secret-capability");
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = format!(
            "http://{}/api/internal/router-tools/list_secrets",
            proxy.addr
        );
        assert_eq!(
            client
                .post(&url)
                .header(CAPABILITY_HEADER, "forged")
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert!(rx.try_recv().is_err());
        let response = client
            .post(&url)
            .header(CAPABILITY_HEADER, &proxy.token)
            .json(&json!({"arguments":{}}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(response.headers()[CONTENT_TYPE], "application/x-ndjson");
        assert_eq!(
            response.text().await.unwrap(),
            "{\"type\":\"progress\"}\n{\"type\":\"result\"}\n"
        );
        let (tool, capability, body) = rx.recv().await.unwrap();
        assert_eq!(tool, "list_secrets");
        assert_eq!(capability, "actual-secret-capability");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            json!({"arguments":{}})
        );
        // The local host-exec subprocess gets the same temporary capability,
        // never the client capability, and can call the local proxy.
        let exec_token = crate::host_exec::generate_token().unwrap();
        let (exec_addr, exec_task) =
            crate::host_exec::start_host_exec_server(crate::host_exec::HostExecServerConfig {
                local_root: std::env::temp_dir(),
                remote_root: "/remote".into(),
                file_mode: "remote_mcp".into(),
                token: exec_token.clone(),
                data_root: None,
                before_exec: None,
                after_exec: None,
                secrets: None,
                router: Some(crate::host_exec::HostExecRouter {
                    base_url: format!("http://{}", proxy.addr),
                    capability: proxy.token.clone(),
                }),
            })
            .await
            .unwrap();
        let executed: serde_json::Value = client.post(format!("http://{exec_addr}/exec")).bearer_auth(exec_token)
            .json(&json!({"command": "curl -fsS -X POST -H \"content-type: application/json\" -H \"x-multicc-router-capability: $MULTICC_ROUTER_CAPABILITY\" -d '{}' \"$MULTICC_BASE_URL/api/internal/router-tools/list_secrets\" >/dev/null"})).send().await.unwrap().json().await.unwrap();
        assert_eq!(executed["exitCode"], 0, "{executed}");
        let (_, forwarded_capability, _) = rx.recv().await.unwrap();
        assert_eq!(forwarded_capability, "actual-secret-capability");
        exec_task.abort();
        let proxy_addr = proxy.addr;
        let proxy_token = proxy.token.clone();
        drop(proxy);
        tokio::task::yield_now().await;
        let after_close = client
            .post(url)
            .header(CAPABILITY_HEADER, &proxy_token)
            .send()
            .await;
        assert!(
            after_close.is_err() || after_close.unwrap().status() == StatusCode::FORBIDDEN,
            "proxy listener {proxy_addr} remains usable"
        );
        upstream.abort();
    }

    #[tokio::test]
    async fn bare_ssh_bootstrap_registers_and_runs_router_mcp() {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let root = std::env::temp_dir().join(format!(
            "multicc-remote-router-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let script =
            multicc_core::agy_remote::build_remote_bootstrap_script(Some(root.to_str().unwrap()));
        let status = tokio::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .status()
            .await
            .unwrap();
        assert!(status.success());
        let config: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join(".gemini/config/mcp_config.json")).unwrap(),
        )
        .unwrap();
        assert!(config["mcpServers"]["multicc_host_exec"].is_object());
        let mcp = &config["mcpServers"]["multicc_router"];
        let router_script = mcp["args"][0].as_str().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = Router::new().route("/api/internal/router-tools/{tool}", post(|Path(tool): Path<String>, headers: HeaderMap, body: Bytes| async move {
            assert_eq!(tool, "get_task_context");
            assert_eq!(headers[CAPABILITY_HEADER], "temporary-capability");
            assert_eq!(serde_json::from_slice::<serde_json::Value>(&body).unwrap(), json!({"arguments":{"id":42}}));
            Response::builder().header(CONTENT_TYPE, "application/x-ndjson").body(Body::from("{\"type\":\"progress\",\"progress\":{\"message\":\"working\"}}\n{\"type\":\"result\",\"result\":{\"ok\":true}}\n")).unwrap()
        }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut child = tokio::process::Command::new(mcp["command"].as_str().unwrap())
            .arg(router_script)
            .env("MULTICC_BASE_URL", format!("http://{addr}"))
            .env("MULTICC_ROUTER_CAPABILITY", "temporary-capability")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/list\"}\n")
            .await
            .unwrap();
        let listing: serde_json::Value =
            serde_json::from_str(&stdout.next_line().await.unwrap().unwrap()).unwrap();
        assert!(listing["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["name"] == "get_task_context"));
        for desktop_tool in ["desktop_inspect", "desktop_snap", "desktop_act"] {
            assert!(
                listing["result"]["tools"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["name"] == desktop_tool),
                "Client-tunneled Agy sessions must see {desktop_tool} to control Client's own desktop"
            );
        }
        stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{\"name\":\"get_task_context\",\"arguments\":{\"id\":42},\"_meta\":{\"progressToken\":\"p\"}}}\n").await.unwrap();
        let progress: serde_json::Value =
            serde_json::from_str(&stdout.next_line().await.unwrap().unwrap()).unwrap();
        let result: serde_json::Value =
            serde_json::from_str(&stdout.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(progress["method"], "notifications/progress");
        assert_eq!(result["result"]["structuredContent"], json!({"ok":true}));
        assert_eq!(result["result"]["isError"], false);
        drop(stdin);
        assert!(child.wait().await.unwrap().success());
        server.abort();
        std::fs::remove_dir_all(root).unwrap();
    }
}
