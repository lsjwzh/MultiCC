//! Scoped authorization at the front door
//! (`native/gateway/src/app/scoped_auth.rs`, `multicc_core::http_gate`,
//! `multicc_core::workspace_sharing`).
//!
//! Every claimed, non-public, non-relay request evaluates
//! `machines.authorize(req) || fleetSharingRuntime.authorizeRequest({ token,
//! grant, method, pathname }) === true`. The front door keeps both halves
//! working in that order and never widens them: a share grant opens exactly the
//! plan the native source-workspace store records for that token, no other
//! workspace and no other route.

use crate::common;

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "secret-token-1";
/// The peer every share-scoped request in these tests claims to come from. The
/// decision must not depend on it beyond the existing lan-only allowlist.
const EXTERNAL_IP: &str = "203.0.113.9";
const PRESETS: &str = "/api/agent-presets";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-scoped-auth-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|error| {
            panic!(
                "JSON response: {error}; status {} body {:?}",
                self.status, self.body
            )
        })
    }

    fn assert_auth_required(&self, what: &str) {
        assert_eq!(self.status, 403, "{what}: body {:?}", self.body);
        assert_eq!(self.json()["code"], json!("AUTH_REQUIRED"), "{what}");
    }
}

struct Gateway {
    dir: PathBuf,
    port: u16,
    child: Child,
}

impl Gateway {
    fn start(tag: &str) -> Self {
        Self::start_with(tag, None)
    }

    /// `machines`: an optional `machines.json` registry written into the data
    /// root before the gateway starts, which is how a machine grant is
    /// provisioned in production (`multicc_core::machines::store`).
    fn start_with(tag: &str, machines: Option<Value>) -> Self {
        let mut last_log = String::new();
        for attempt in 0..6 {
            match Self::start_once(&format!("{tag}-{attempt}"), machines.as_ref()) {
                Ok(gateway) => return gateway,
                Err((log, retryable)) => {
                    last_log = log;
                    if !retryable {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        panic!("gateway never became ready\n{last_log}");
    }

    fn start_once(tag: &str, machines: Option<&Value>) -> Result<Self, (String, bool)> {
        let dir = unique(tag);
        let data = dir.join("data");
        let home = dir.join("home");
        for path in [&dir, &data, &home, &dir.join("public")] {
            fs::create_dir_all(path).unwrap();
        }
        fs::write(
            dir.join("public").join("agent-presets.json"),
            r#"{"presets":[]}"#,
        )
        .unwrap();
        if let Some(registry) = machines {
            fs::write(data.join("machines.json"), registry.to_string()).unwrap();
        }
        let port = free_port();
        let log = fs::File::create(dir.join("gateway.log")).unwrap();
        let mut command = Command::new(GATEWAY_BIN);
        command
            .arg("serve")
            .arg("--cwd")
            .arg(&dir)
            .arg("--no-node")
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", TOKEN)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Scoped Auth Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Scoped Auth Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for key in [
            "TMPDIR",
            "SystemRoot",
            "SYSTEMROOT",
            "windir",
            "TEMP",
            "TMP",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("spawn multicc-gateway");
        let mut gateway = Self { dir, port, child };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(Some(status)) = gateway.child.try_wait() {
                let log = gateway.log();
                let retryable = log.contains("EADDRINUSE") || log.contains("cannot bind");
                return Err((format!("{log}\nchild exited: {status}"), retryable));
            }
            if gateway.readyz() {
                return Ok(gateway);
            }
            if Instant::now() >= deadline {
                return Err((gateway.log(), false));
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn readyz(&self) -> bool {
        let Ok(mut stream) = TcpStream::connect(("127.0.0.1", self.port)) else {
            return false;
        };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        if stream
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .is_err()
        {
            return false;
        }
        let mut buf = [0_u8; 64];
        match stream.read(&mut buf) {
            Ok(n) if n > 0 => String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200"),
            _ => false,
        }
    }

    fn log(&self) -> String {
        fs::read_to_string(self.dir.join("gateway.log")).unwrap_or_default()
    }

    fn get_with(&self, url: &str, extra: &[(&str, &str)]) -> Response {
        self.exchange("GET", url, None, extra)
    }

    fn post_json(&self, url: &str, body: Value, extra: &[(&str, &str)]) -> Response {
        let encoded = body.to_string();
        self.exchange("POST", url, Some(&encoded), extra)
    }

    fn delete_with(&self, url: &str, extra: &[(&str, &str)]) -> Response {
        self.exchange("DELETE", url, None, extra)
    }

    /// Creates a real workspace directory on disk and registers it via the
    /// native `POST /api/directories` endpoint, returning its directory id.
    fn create_directory(&self, name: &str) -> String {
        let workspace = self.dir.join("workspaces").join(name);
        fs::create_dir_all(&workspace).unwrap();
        let response = self.post_json(
            "/api/directories",
            json!({
                "path": workspace.to_string_lossy(),
                "name": name,
            }),
            &[],
        );
        assert_eq!(
            response.status,
            200,
            "create directory {name}: body {:?}\n{}",
            response.body,
            self.log()
        );
        let body = response.json();
        body["directory"]["id"]
            .as_str()
            .or_else(|| body["id"].as_str())
            .unwrap_or_else(|| panic!("directory id missing in {body}"))
            .to_string()
    }

    /// Publishes a native workspace share on `directory_id` and imports it to
    /// obtain the `(token, grant)` pair.
    fn create_and_import_share(&self, directory_id: &str) -> (String, String) {
        const SHARE_PASSWORD: &str = "share-pass-123";
        let created = self.post_json(
            &format!("/api/fleets/{directory_id}/share"),
            json!({ "password": SHARE_PASSWORD }),
            &[],
        );
        assert_eq!(
            created.status,
            200,
            "create share: body {:?}\n{}",
            created.body,
            self.log()
        );
        let token = created.json()["token"]
            .as_str()
            .unwrap_or_else(|| panic!("share token missing in {}", created.body))
            .to_string();
        let imported = self.post_json(
            &format!("/api/fleet-shares/{token}/import"),
            json!({ "password": SHARE_PASSWORD }),
            &[("Host", "dashboard.example.test")],
        );
        assert_eq!(
            imported.status,
            200,
            "import share: body {:?}\n{}",
            imported.body,
            self.log()
        );
        let body = imported.json();
        let grant = body["capability"]["grant"]
            .as_str()
            .or_else(|| body["grant"].as_str())
            .unwrap_or_else(|| panic!("share grant missing in {body}"))
            .to_string();
        (token, grant)
    }

    fn exchange(
        &self,
        method: &str,
        url: &str,
        body: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Response {
        let mut host = "localhost";
        let mut request_id = "scoped-req-1";
        let mut lines = String::new();
        for &(name, value) in extra {
            if name.eq_ignore_ascii_case("host") {
                host = value;
            } else if name.eq_ignore_ascii_case("x-request-id") {
                request_id = value;
            } else {
                lines.push_str(name);
                lines.push_str(": ");
                lines.push_str(value);
                lines.push_str("\r\n");
            }
        }
        let payload = body.unwrap_or("");
        let mut request = format!(
            "{method} {url} HTTP/1.1\r\nHost: {host}\r\nX-Request-Id: {request_id}\r\n{lines}"
        );
        if body.is_some() {
            request.push_str("Content-Type: application/json\r\n");
            request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        request.push_str("Connection: close\r\n\r\n");
        request.push_str(payload);
        let mut raw = Vec::new();
        for attempt in 0..4 {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect gateway");
            stream
                .set_read_timeout(Some(Duration::from_secs(30)))
                .unwrap();
            stream.write_all(request.as_bytes()).unwrap();
            raw.clear();
            match stream.read_to_end(&mut raw) {
                Ok(_) => break,
                Err(error)
                    if raw.is_empty()
                        && attempt < 3
                        && matches!(
                            error.kind(),
                            std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::BrokenPipe
                        ) =>
                {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => panic!("gateway exchange failed: {error:?}"),
            }
        }
        let split = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("response headers");
        let head = String::from_utf8_lossy(&raw[..split]);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("status line");
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
            .collect();
        Response {
            status,
            headers,
            body: String::from_utf8_lossy(&raw[split + 4..]).into_owned(),
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// The headers a remote fleet client sends: an external peer on the wire, a
/// dashboard host, and the share pair.
fn fleet_headers<'a>(token: &'a str, grant: &'a str) -> Vec<(&'static str, &'a str)> {
    vec![
        ("Host", "dashboard.example.test"),
        ("X-Forwarded-For", EXTERNAL_IP),
        ("X-Multicc-Fleet-Token", token),
        ("X-Multicc-Fleet-Grant", grant),
    ]
}

#[test]
fn a_fleet_scope_opens_a_claimed_route_without_minting_a_session() {
    let gateway = Gateway::start("fleet-allow");
    let shared_id = gateway.create_directory("shared-workspace");
    let (token, grant) = gateway.create_and_import_share(&shared_id);

    let response = gateway.get_with(PRESETS, &fleet_headers(&token, &grant));
    assert_eq!(
        response.status,
        200,
        "body {:?}\n{}",
        response.body,
        gateway.log()
    );
    assert!(
        response.json()["presets"].is_array(),
        "expected presets array: {}",
        response.body
    );
    // A share grants access, never an identity: the response is a plain 200
    // without a login redirect or a session cookie.
    assert_eq!(response.header("set-cookie"), None);
}

#[test]
fn a_share_scope_never_widens_the_routes_the_store_allows() {
    let gateway = Gateway::start("fleet-narrow");
    let shared_id = gateway.create_directory("shared-workspace");
    let (token, grant) = gateway.create_and_import_share(&shared_id);

    // `/api/server-info` is outside the share plan; the same credentials must
    // be refused by the ordinary gate.
    let refusal = gateway.get_with("/api/server-info", &fleet_headers(&token, &grant));
    refusal.assert_auth_required("unshared route");

    // The scope is per request: the allowed read route still works.
    assert_eq!(
        gateway
            .get_with(PRESETS, &fleet_headers(&token, &grant))
            .status,
        200
    );
}

#[test]
fn an_incomplete_or_wrong_scope_credential_falls_back_to_ordinary_auth() {
    let gateway = Gateway::start("fleet-partial");
    let shared_id = gateway.create_directory("shared-workspace");
    let (token, grant) = gateway.create_and_import_share(&shared_id);

    let incomplete: Vec<Vec<(&str, &str)>> = vec![
        vec![("X-Multicc-Fleet-Token", token.as_str())],
        vec![("X-Multicc-Fleet-Grant", grant.as_str())],
        vec![
            ("X-Multicc-Fleet-Token", ""),
            ("X-Multicc-Fleet-Grant", grant.as_str()),
        ],
        vec![
            ("X-Multicc-Fleet-Token", token.as_str()),
            ("X-Multicc-Fleet-Grant", ""),
        ],
        vec![
            ("X-Multicc-Fleet-Token", token.as_str()),
            ("X-Multicc-Fleet-Grant", "wrong-grant"),
        ],
    ];
    for extra in incomplete {
        let mut headers = vec![
            ("Host", "dashboard.example.test"),
            ("X-Forwarded-For", EXTERNAL_IP),
        ];
        headers.extend(extra.iter().copied());
        let response = gateway.get_with(PRESETS, &headers);
        response.assert_auth_required(&format!("{extra:?}"));
    }

    // `||` semantics: a failed fleet scope does not block a valid ordinary
    // access token on the same request.
    let mut headers = fleet_headers(&token, "wrong-grant");
    headers.push(("X-Access-Token", TOKEN));
    assert_eq!(
        gateway.get_with(PRESETS, &headers).status,
        200,
        "{}",
        gateway.log()
    );
}

#[test]
fn only_the_shared_directory_is_open_to_a_share_grant() {
    let gateway = Gateway::start("fleet-directory");
    let shared_id = gateway.create_directory("shared-workspace");
    let other_id = gateway.create_directory("other-workspace");
    let (token, grant) = gateway.create_and_import_share(&shared_id);

    let shared_url = format!("/api/directories/{shared_id}/sessions");
    let other_url = format!("/api/directories/{other_id}/sessions");

    let allowed = gateway.get_with(&shared_url, &fleet_headers(&token, &grant));
    assert_eq!(
        allowed.status,
        200,
        "body {:?}\n{}",
        allowed.body,
        gateway.log()
    );
    assert_eq!(allowed.json()["directory"]["id"], json!(shared_id));

    let denied = gateway.get_with(&other_url, &fleet_headers(&token, &grant));
    denied.assert_auth_required("other workspace");

    // Revoking the share closes the previously shared directory immediately.
    let revoked = gateway.delete_with(&format!("/api/fleets/{shared_id}/share/{token}"), &[]);
    assert_eq!(
        revoked.status,
        200,
        "revoke share: {:?}\n{}",
        revoked.body,
        gateway.log()
    );
    gateway
        .get_with(&shared_url, &fleet_headers(&token, &grant))
        .assert_auth_required("revoked share");
}

/// `machines.json` written by a pairing (`multicc_core::machines::store`). The
/// credential is `mcg_` plus 48 hex-ish characters; only its SHA-256 digest is
/// stored.
const MACHINE_CREDENTIAL: &str = "mcg_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MACHINE_DIGEST: &str = "1c81d99cbedcb23aa3b43c9ad338a2716ef3c2e2d82cdc147dae729606ebac0d";

fn machines_registry() -> Value {
    json!({
        "version": 1,
        "id": "machine_local_1",
        "name": "this computer",
        "peers": [],
        "grants": [{
            "id": "grant_laptop_1",
            "ownerId": "machine_peer_1",
            "name": "laptop",
            "digest": MACHINE_DIGEST,
            "createdAt": "2026-11-15T00:00:00Z",
        }],
    })
}

#[test]
fn a_machine_grant_opens_claimed_routes_and_rejects_unknown_grants() {
    let gateway = Gateway::start_with("machine-grant", Some(machines_registry()));
    let response = gateway.get_with(
        PRESETS,
        &[
            ("Host", "dashboard.example.test"),
            ("X-Multicc-Machine-Grant", MACHINE_CREDENTIAL),
        ],
    );
    assert_eq!(
        response.status,
        200,
        "body {:?}\n{}",
        response.body,
        gateway.log()
    );
    assert!(response.json()["presets"].is_array());

    // A credential the registry does not know is no grant, and a machine header
    // suppresses the cookie/token fallback (`!machineHeader`) — so this is a
    // refusal even though the same request carries the access token.
    let unknown = format!("mcg_{}", "b".repeat(48));
    gateway
        .get_with(
            PRESETS,
            &[
                ("Host", "dashboard.example.test"),
                ("X-Multicc-Machine-Grant", &unknown),
                ("X-Access-Token", TOKEN),
            ],
        )
        .assert_auth_required("unknown machine grant");
}

#[test]
fn a_machine_grant_precedes_the_share_pair_in_scope_evaluation() {
    let gateway = Gateway::start_with("machine-then-fleet", Some(machines_registry()));
    // Valid machine grant alongside bogus fleet headers still succeeds because
    // `machines.authorize` precedes and short-circuits the fleet share check.
    let response = gateway.get_with(
        PRESETS,
        &[
            ("Host", "dashboard.example.test"),
            ("X-Multicc-Machine-Grant", MACHINE_CREDENTIAL),
            ("X-Multicc-Fleet-Token", "nonexistent-token"),
            ("X-Multicc-Fleet-Grant", "nonexistent-grant"),
        ],
    );
    assert_eq!(response.status, 200, "{}", gateway.log());
}
