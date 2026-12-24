//! End-to-end TLS verification coverage for `multicc_cpr::transport::Exchange`:
//! - Without trusting the local test CA, `Exchange::open()` fails with
//!   `UPSTREAM_CONNECT_FAILED` and `UnknownIssuer`.
//! - With `NODE_EXTRA_CA_CERTS` pointing at the test CA PEM, `Exchange::open()`
//!   completes TLS handshake and reads the upstream response.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Once};
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use multicc_cpr::transport::Exchange;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use serde_json::{json, Value};

const GOLDEN: &str = include_str!("fixtures/account-subscription.json");

fn pem_der(pem: &str, label: &str) -> Vec<u8> {
    let begin = format!("-----BEGIN {label}-----");
    let end = format!("-----END {label}-----");
    let mut body = String::new();
    let mut inside = false;
    for line in pem.lines() {
        if line.trim() == begin {
            inside = true;
        } else if line.trim() == end {
            break;
        } else if inside {
            body.push_str(line.trim());
        }
    }
    base64::engine::general_purpose::STANDARD
        .decode(body)
        .expect("PEM base64")
}

fn tls_config(golden: &Value) -> Arc<ServerConfig> {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
    let cert = pem_der(golden["tls"]["certPem"].as_str().unwrap(), "CERTIFICATE");
    let key = base64::engine::general_purpose::STANDARD
        .decode(golden["tls"]["keyPkcs8B64"].as_str().unwrap())
        .expect("PKCS8 DER");
    let config = ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(cert)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)),
        )
        .expect("server certificate");
    Arc::new(config)
}

fn spawn_tls_upstream(config: Arc<ServerConfig>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tls upstream");
    let addr = listener.local_addr().expect("tls upstream addr");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let config = Arc::clone(&config);
            std::thread::spawn(move || {
                let conn = match ServerConnection::new(config) {
                    Ok(conn) => conn,
                    Err(_) => return,
                };
                let mut tls = StreamOwned::new(conn, stream);
                let mut buf = [0u8; 4096];
                let _ = tls.read(&mut buf);
                let body = r#"{"ok":true}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = tls.write_all(resp.as_bytes());
                let _ = tls.flush();
            });
        }
    });
    addr
}

fn spawn_connect_proxy(upstream: std::net::SocketAddr) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind connect proxy");
    let addr = listener.local_addr().expect("connect proxy addr");
    std::thread::spawn(move || {
        for mut client in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut req = Vec::new();
                let mut byte = [0u8; 1];
                while req.len() < 8192 {
                    if client.read_exact(&mut byte).is_err() {
                        return;
                    }
                    req.push(byte[0]);
                    if req.ends_with(b"\r\n\r\n") {
                        break;
                    }
                }
                let Ok(mut server) = TcpStream::connect(upstream) else {
                    return;
                };
                if client
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .is_err()
                {
                    return;
                }
                let mut client_r = match client.try_clone() {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
                let mut server_w = match server.try_clone() {
                    Ok(stream) => stream,
                    Err(_) => return,
                };
                let pump = std::thread::spawn(move || {
                    let _ = std::io::copy(&mut client_r, &mut server_w);
                });
                let _ = std::io::copy(&mut server, &mut client);
                let _ = pump.join();
            });
        }
    });
    format!("http://127.0.0.1:{}", addr.port())
}

fn make_plan(proxy_url: &str) -> String {
    json!({
        "route": {
            "protocol": "codex",
            "providerId": "relay-test",
            "mainProviderId": "relay-test",
            "sessionId": "session-tls-test",
            "role": "main",
            "agentRole": "default",
            "routeName": "default",
            "model": "gpt-5",
            "apiPath": "/responses",
            "query": "",
            "isStream": false
        },
        "providerName": "Relay TLS Test",
        "url": "https://api.anthropic.com/codex-proxy/relay-test/responses",
        "method": "POST",
        "headers": { "content-type": "application/json" },
        "body": "{}",
        "mode": "raw",
        "proxyUrl": proxy_url,
        "connectTimeoutMs": 5000,
        "headersTimeoutMs": 5000
    })
    .to_string()
}

#[tokio::test]
async fn cpr_exchange_honors_node_extra_ca_certs_for_relay_tls() {
    let golden: Value = serde_json::from_str(GOLDEN).expect("golden fixture");
    let upstream = spawn_tls_upstream(tls_config(&golden));
    let proxy = spawn_connect_proxy(upstream);

    // 1. Untrusted self-signed CA must fail with UPSTREAM_CONNECT_FAILED + UnknownIssuer.
    std::env::remove_var("NODE_EXTRA_CA_CERTS");
    let untrusted = Exchange::new(make_plan(&proxy)).expect("build untrusted exchange");
    let err = untrusted
        .open()
        .await
        .expect_err("untrusted CA should fail TLS handshake");
    assert!(
        err.contains("UPSTREAM_CONNECT_FAILED") && err.contains("UnknownIssuer"),
        "expected UPSTREAM_CONNECT_FAILED + UnknownIssuer, got: {err}"
    );

    // 2. Providing the CA via NODE_EXTRA_CA_CERTS lets CPR verify the relay endpoint.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let ca_path = std::env::temp_dir().join(format!(
        "multicc-cpr-extra-ca-{}-{nanos}.pem",
        std::process::id()
    ));
    fs::write(&ca_path, golden["tls"]["caPem"].as_str().unwrap()).expect("write ca pem");
    std::env::set_var("NODE_EXTRA_CA_CERTS", &ca_path);

    let trusted = Exchange::new(make_plan(&proxy)).expect("build trusted exchange");
    let opened = trusted
        .open()
        .await
        .expect("NODE_EXTRA_CA_CERTS should allow TLS handshake");
    assert_eq!(opened["status"], 200);
    trusted.close().await;

    std::env::remove_var("NODE_EXTRA_CA_CERTS");
    let _ = fs::remove_file(&ca_path);
}
