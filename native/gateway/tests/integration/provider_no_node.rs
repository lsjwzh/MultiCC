//! Production gateway assertion with a temporary home and synthetic credentials.
use crate::common;

use std::{
    fs,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use reqwest::{Client, Method, RequestBuilder, Response};
use serde_json::{json, Value};

const ACCESS: &str = "fixture-admin-no-node";
const SHARED: &str = "fixture-relay-secret";
const PROVIDER_KEY: &str = "fixture-provider-key";

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(seed: impl FnOnce(&Path)) -> Self {
        Self::start_with_env(seed, &[]).await
    }

    async fn start_with_env(seed: impl FnOnce(&Path), extra_env: &[(&str, String)]) -> Self {
        let root = std::env::temp_dir().join(format!(
            "multicc-provider-no-node-{}",
            multicc_core::random_id::random_uuid_v4().expect("test ID"),
        ));
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        fs::write(
            data.join("providers.json"),
            r#"{"providers":[],"version":77}"#,
        )
        .unwrap();
        seed(&root);
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // Keep the gateway log: a start failure is otherwise undiagnosable.
        let log_path = root.join("gateway.log");
        let log = fs::File::create(&log_path).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_multicc-gateway"));
        command
            .args(["serve", "--cwd"])
            .arg(&root)
            .arg("--no-node")
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", ACCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log));
        for (key, value) in extra_env {
            command.env(key, value);
        }
        // Winsock cannot initialise without SystemRoot on Windows, and the
        // temp directories stay reachable for whatever the gateway spills.
        for key in ["SystemRoot", "SYSTEMROOT", "windir", "TEMP", "TMP"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        common::configure_gateway_command(&mut command);
        let child = command.spawn().expect("start production gateway");
        let mut gateway = Self {
            root,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(2))
                .build()
                .unwrap(),
        };
        // 30s wall clock: cold starts on a loaded shared runner can exceed 5s,
        // and on Windows a refused loopback connect itself costs ~2s per probe.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let mut last = String::new();
        while std::time::Instant::now() < deadline {
            if let Some(status) = gateway.child.try_wait().unwrap() {
                panic!(
                    "production gateway exited before it was healthy ({status})\n{}",
                    gateway.log()
                );
            }
            match gateway.request(Method::GET, "/readyz").send().await {
                Ok(response) if response.status().is_success() => return gateway,
                Ok(response) => last = format!("HTTP {}", response.status()),
                Err(error) => last = error.to_string(),
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "production gateway did not start (last probe: {last})\n{}",
            gateway.log()
        );
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("Host", "relay.example")
    }

    fn admin(&self, method: Method, path: &str) -> RequestBuilder {
        self.request(method, path).header("x-access-token", ACCESS)
    }

    async fn admin_json(&self, method: Method, path: &str, status: u16) -> Value {
        json_body(self.admin(method, path).send().await.unwrap(), status).await
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

async fn json_body(response: Response, status: u16) -> Value {
    assert_eq!(response.status().as_u16(), status);
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

#[tokio::test]
async fn no_node_persists_provider_and_checks_scoped_relay_lifecycle() {
    let gateway = Gateway::start(|_| {}).await;
    let config = json!({"appType":"claude","name":"Fixture","model":"fixture-model",
        "baseUrl":"http://127.0.0.1:9","authToken":PROVIDER_KEY});
    let send_create = |request: RequestBuilder| {
        request
            .header("content-type", "application/json")
            .body(config.to_string())
    };
    let denied = send_create(gateway.request(Method::POST, "/api/providers"))
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);
    let row = json_body(
        send_create(gateway.admin(Method::POST, "/api/providers"))
            .send()
            .await
            .unwrap(),
        200,
    )
    .await;
    let provider_id = row["id"].as_str().expect("created provider ID");
    let store = fs::read_to_string(gateway.root.join("data/providers.json")).unwrap();
    let store: Value = serde_json::from_str(&store).unwrap();
    assert_eq!(store["version"], 77);
    assert_eq!(store["providers"][0]["id"], provider_id);
    let catalog = gateway
        .admin(Method::GET, "/api/providers?appType=claude")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(catalog.contains(provider_id));
    assert!(!catalog.contains(PROVIDER_KEY));

    let response = gateway
        .admin(
            Method::POST,
            &format!("/api/providers/claude/{provider_id}/relay-share"),
        )
        .header("content-type", "application/json")
        .body(json!({"publicBaseUrl":"http://relay.example","token":SHARED}).to_string())
        .send()
        .await
        .unwrap();
    let share = json_body(response, 200).await;
    let share_id = share["share"]["id"].as_str().unwrap();
    let code = share["code"]
        .as_str()
        .unwrap()
        .strip_prefix("mcrelay1.")
        .unwrap();
    let code: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(code).unwrap()).unwrap();
    let credential = code["authToken"].as_str().unwrap();
    let wrong_scope = gateway
        .request(Method::GET, "/claude-proxy/other/remote/models")
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_scope.status(), reqwest::StatusCode::FOUND);
    let models = format!("/claude-proxy/{provider_id}/remote/models");
    let response = gateway
        .request(Method::GET, &models)
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(response, 200).await["models"],
        json!(["fixture-model"])
    );

    let path = format!("/api/provider-relay-shares/{share_id}");
    let response = gateway.admin(Method::DELETE, &path).send().await.unwrap();
    let revoked = json_body(response, 200).await;
    assert_eq!(revoked["share"]["accessCount"], 1);
    assert!(!revoked.to_string().contains(SHARED));
    let response = gateway
        .request(Method::GET, &models)
        .bearer_auth(credential)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::FOUND);
    let response = gateway
        .admin(Method::GET, &format!("{path}/code"))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::GONE);
}

#[tokio::test]
async fn no_node_force_delete_detaches_active_and_saved_cli_routes() {
    let gateway = Gateway::start(|root| {
        fs::write(root.join("data/providers.json"), json!([
            {"appType":"claude","id":"old","name":"Old route"},
            {"appType":"claude","id":"saved-only","name":"Saved route"}
        ]).to_string()).unwrap();
        fs::write(root.join("data/sessions.json"), json!([
            {"id":"main","kind":"chat","cli":"claude","provider":"old","model":"main-model"},
            {"id":"switched","kind":"chat","cli":"codex","provider":"codex-official","model":"active-model",
             "cliStates":{
                 "claude":{"provider":"old","model":"old-model","cliSessionId":"saved-chat","effort":"high",
                           "subagent":{"providerId":"saved-only","model":"sub-model"}},
                 "opencode":{"provider":"saved-only","providerSelection":{"mode":"auto","candidates":[
                     {"providerId":"saved-only"},{"providerId":"other","model":"kept-model"}]}}
             }}
        ]).to_string()).unwrap();
    }).await;

    for (provider, kinds) in [
        ("old", vec!["main", "cli_state"]),
        ("saved-only", vec!["cli_state", "cli_state"]),
    ] {
        let path = format!("/api/providers/claude/{provider}");
        let conflict = gateway.admin_json(Method::DELETE, &path, 409).await;
        assert_eq!(conflict["forceable"], true);
        assert_eq!(
            conflict["references"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| r["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            kinds
        );
        let deleted = gateway
            .admin_json(Method::DELETE, &format!("{path}?force=1"), 200)
            .await;
        assert_eq!(deleted["ok"], true);
        assert_eq!(deleted["forced"], true);
        assert_eq!(deleted["detached"].as_array().unwrap().len(), 2);
    }
    let main = gateway
        .admin_json(Method::GET, "/api/sessions/main", 200)
        .await;
    assert_eq!(main["provider"], Value::Null);
    // The session GET summarizes saved CLI profiles and omits resume IDs.
    let stored: Value =
        serde_json::from_slice(&fs::read(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let switched = rows.iter().find(|r| r["id"] == "switched").unwrap();
    assert_eq!(switched["cli"], "codex");
    assert_eq!(switched["model"], "active-model");
    assert_eq!(switched["provider"], "codex-official");
    assert_eq!(
        switched["cliStates"]["claude"],
        json!({
            "provider":null,"model":null,"subagent":null,"cliSessionId":"saved-chat","effort":"high"
        })
    );
    assert_eq!(
        switched["cliStates"]["opencode"],
        json!({
            "provider":"other","model":"kept-model","providerSelection":null
        })
    );
}

#[tokio::test]
async fn no_node_deletes_official_account_lane_like_any_other_route() {
    const ACCOUNT: &str = "0123456789abcdef";
    let gateway = Gateway::start(|root| {
        let codex = root
            .join("home/.multicc/official-accounts/codex")
            .join(ACCOUNT);
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("account.json"), r#"{"label":"main"}"#).unwrap();
        fs::write(
            codex.join("auth.json"),
            r#"{"tokens":{"access_token":"fixture-codex-oauth","account_id":"fixture-acct"}}"#,
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"bound","kind":"chat","cli":"codex",
                 "provider":format!("codex-official-{ACCOUNT}"),"model":"m"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    // The built-in terminal lane stays undeletable; it is the machine login.
    let builtin = gateway
        .admin_json(Method::DELETE, "/api/providers/codex/codex-official", 400)
        .await;
    assert!(builtin["error"].as_str().unwrap().contains("内置线路"));

    // The account lane answers the ordinary in-use conflict, not a redirect
    // to some separate official-account entry.
    let path = format!("/api/providers/codex/codex-official-{ACCOUNT}");
    let conflict = gateway.admin_json(Method::DELETE, &path, 409).await;
    assert_eq!(conflict["code"], "PROVIDER_IN_USE");
    assert_eq!(conflict["forceable"], true);
    assert_eq!(conflict["references"][0]["sessionId"], "bound");

    let deleted = gateway
        .admin_json(Method::DELETE, &format!("{path}?force=1"), 200)
        .await;
    assert_eq!(
        deleted["ok"], true,
        "official lane delete failed: {deleted}"
    );
    assert_eq!(deleted["forced"], true);
    // The account itself is gone, and the session no longer points at it.
    assert!(!gateway
        .root
        .join("home/.multicc/official-accounts/codex")
        .join(ACCOUNT)
        .exists());
    let stored: Value =
        serde_json::from_slice(&fs::read(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let row = rows.iter().find(|r| r["id"] == "bound").unwrap();
    assert_eq!(row["provider"], Value::Null);
}

#[tokio::test]
async fn no_node_force_delete_clears_task_slot_saved_and_active_lanes() {
    let gateway = Gateway::start(|root| {
        fs::write(
            root.join("data/providers.json"),
            json!([
                {"appType":"claude","id":"slot-lane","name":"Slot saved lane"},
                {"appType":"claude","id":"slot-active","name":"Slot active lane"}
            ])
            .to_string(),
        )
        .unwrap();
        fs::write(root.join("data/sessions.json"), json!([
            {"id":"slot-saved","kind":"chat","cli":"codex","provider":"codex-official","model":"m",
             "taskExecutionSlot":true,
             "cliStates":{"claude":{"provider":"slot-lane","model":"m2"}}},
            {"id":"slot-active","kind":"chat","cli":"claude","provider":"slot-active","model":"m3",
             "taskExecutionSlot":true}
        ]).to_string()).unwrap();
    })
    .await;

    for (provider, session) in [("slot-lane", "slot-saved"), ("slot-active", "slot-active")] {
        let path = format!("/api/providers/claude/{provider}");
        let conflict = gateway.admin_json(Method::DELETE, &path, 409).await;
        assert_eq!(
            conflict["forceable"], true,
            "task slots must not block force delete: {provider}"
        );
        let deleted = gateway
            .admin_json(Method::DELETE, &format!("{path}?force=1"), 200)
            .await;
        assert_eq!(
            deleted["ok"], true,
            "force delete failed: {provider}: {deleted}"
        );
        let stored: Value =
            serde_json::from_slice(&fs::read(gateway.root.join("data/sessions.json")).unwrap())
                .unwrap();
        let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
        let row = rows.iter().find(|r| r["id"] == session).unwrap();
        if provider == "slot-lane" {
            assert_eq!(row["cliStates"]["claude"]["provider"], Value::Null);
        } else {
            assert_eq!(row["provider"], Value::Null);
        }
    }
}

#[tokio::test]
async fn no_node_force_delete_does_not_backfill_removed_global_smart_candidate() {
    let gateway = Gateway::start(|root| {
        fs::write(
            root.join("data/providers.json"),
            json!([{"appType":"claude","id":"smart-route","name":"Smart route"}]).to_string(),
        )
        .unwrap();
        let selection = json!({
            "mode":"auto","presetId":"official:global-smart","routing":{"provider":"smart"},
            "candidates":[
                {"providerId":"claude-official","cli":"claude","autoModel":true},
                {"providerId":"codex-official","cli":"codex","autoModel":true},
                {"providerId":"smart-route","cli":"claude","autoModel":true}
            ]
        });
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"smart-task","kind":"chat","cli":"claude","taskExecutionSlot":true,
                 "providerSelection":selection},
                {"id":"smart-pending","kind":"chat","cli":"claude",
                 "pendingConfiguration":{"cli":"claude","fresh":true,
                                         "profile":{"providerSelection":selection}}}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let path = "/api/providers/claude/smart-route";
    let conflict = gateway.admin_json(Method::DELETE, path, 409).await;
    let refs = conflict["references"].as_array().unwrap();
    assert_eq!(conflict["forceable"], true);
    assert_eq!(refs.len(), 2);
    assert!(refs.iter().all(|r| r["kind"] == "auto_candidate"));

    let deleted = gateway
        .admin_json(Method::DELETE, &format!("{path}?force=1"), 200)
        .await;
    assert_eq!(deleted["detached"].as_array().unwrap().len(), 2);

    let stored: Value =
        serde_json::from_slice(&fs::read(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let slot = rows.iter().find(|r| r["id"] == "smart-task").unwrap();
    let pending = rows.iter().find(|r| r["id"] == "smart-pending").unwrap();
    assert_eq!(pending["pendingConfiguration"]["fresh"], true);
    for selection in [
        &slot["providerSelection"],
        &pending["pendingConfiguration"]["profile"]["providerSelection"],
    ] {
        assert_eq!(selection["mode"], "auto");
        assert_eq!(selection["presetId"], "official:global-smart");
        assert_eq!(selection["routing"]["provider"], "smart");
        let ids: Vec<_> = selection["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["providerId"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["claude-official", "codex-official"]);
    }
}

#[tokio::test]
async fn no_node_force_delete_blocks_virtual_and_detaches_idle_pending_references() {
    let gateway = Gateway::start(|root| {
        let routes = json!([
            {"appType":"claude","id":"old","name":"In a pool"},
            {"appType":"claude","id":"pool","name":"Pool","virtual":{"members":[{"id":"old"}]}},
            {"appType":"claude","id":"pending","name":"Pending switch"},
            {"appType":"codex","id":"codex-target","name":"Codex target"},
            {"appType":"codex","id":"codex-other","name":"Codex other"},
            {"appType":"codex","id":"codex-handoff","name":"Codex handoff"},
            {"appType":"claude","id":"claude-auto","name":"Auto with dead sibling"}
        ]);
        fs::write(root.join("data/providers.json"), routes.to_string()).unwrap();
        fs::write(
            root.join("data/provider-defaults.json"),
            json!({"claude": null, "codex": "codex-target"}).to_string(),
        )
        .unwrap();
        let rows = json!([
            {"id":"switched","kind":"chat","cli":"codex",
             "pendingConfiguration":{"cli":"codex","profile":{"model":"next-model"}},
             "cliStates":{"claude":{"provider":"pending","model":"saved-model"}}},
            {"id":"stale-pending","kind":"chat","cli":"codex","provider":"codex-other","model":"m-old",
             "pendingConfiguration":{"cli":"codex","fresh":false,
              "profile":{"provider":"codex-target","providerSelection":null,"model":"m-next","effort":"high"}}},
            {"id":"switched-away","kind":"chat","cli":"codex","provider":"codex-target","model":"m-old",
             "pendingConfiguration":{"cli":"codex","fresh":false,
              "profile":{"provider":"codex-other","providerSelection":null,"model":"m-other"}}},
            {"id":"handoff-idle","kind":"chat","cli":"codex","provider":"codex-handoff","model":"m-h",
             "pendingConfiguration":{"cli":"claude","fresh":false,"source":"cli_handoff"}},
            {"id":"fresh-idle","kind":"chat","cli":"codex","provider":"codex-other","model":"m-f",
             "pendingConfiguration":{"cli":"codex","fresh":true,
              "profile":{"provider":"codex-handoff","providerSelection":null,"model":"m-h2"}}},
            {"id":"auto-dead-sibling","kind":"chat","cli":"claude","provider":"claude-auto","model":"m-a",
             "providerSelection":{"mode":"auto","candidates":[
                 {"providerId":"claude-auto","model":"m-a"},
                 {"providerId":"already-gone","model":"m-dead"}
             ]}}
        ]);
        fs::write(root.join("data/sessions.json"), rows.to_string()).unwrap();
    })
    .await;

    // 1. Virtual provider members still cannot be force-deleted.
    let blocked = gateway
        .admin_json(Method::DELETE, "/api/providers/claude/old?force=1", 409)
        .await;
    assert_eq!(blocked["forceable"], false);
    assert_eq!(blocked["references"][0]["kind"], "virtual_member");

    // 2. Idle session with pendingConfiguration detaches saved cliStates without losing pendingConfiguration.
    let deleted_saved = gateway
        .admin_json(Method::DELETE, "/api/providers/claude/pending?force=1", 200)
        .await;
    assert_eq!(deleted_saved["ok"], true);
    assert_eq!(deleted_saved["forced"], true);
    let switched = gateway
        .admin_json(Method::GET, "/api/sessions/switched", 200)
        .await;
    assert_eq!(switched["cliStates"]["claude"]["provider"], Value::Null);
    assert_eq!(
        switched["pendingConfiguration"]["profile"]["model"],
        "next-model"
    );

    // 3. Idle sessions with stale pendingConfiguration referencing or switching away from a Codex default route.
    let deleted_codex = gateway
        .admin_json(
            Method::DELETE,
            "/api/providers/codex/codex-target?force=1",
            200,
        )
        .await;
    assert_eq!(deleted_codex["ok"], true);
    assert_eq!(deleted_codex["forced"], true);
    let stale = gateway
        .admin_json(Method::GET, "/api/sessions/stale-pending", 200)
        .await;
    assert_eq!(stale["provider"], Value::Null);
    assert_eq!(stale["model"], Value::Null);
    assert_eq!(stale["effort"], "high");
    assert_eq!(stale["pendingConfiguration"], Value::Null);
    let switched_away = gateway
        .admin_json(Method::GET, "/api/sessions/switched-away", 200)
        .await;
    assert_eq!(switched_away["provider"], "codex-other");
    assert_eq!(switched_away["model"], "m-other");
    assert_eq!(switched_away["pendingConfiguration"], Value::Null);
    let defaults = gateway
        .admin_json(Method::GET, "/api/provider-defaults", 200)
        .await;
    assert_eq!(defaults["codex"], Value::Null);

    // 4. Idle session with cli_handoff/fresh pendingConfiguration preserves staged handoff metadata while detaching.
    let deleted_handoff = gateway
        .admin_json(
            Method::DELETE,
            "/api/providers/codex/codex-handoff?force=1",
            200,
        )
        .await;
    assert_eq!(deleted_handoff["ok"], true);
    let handoff = gateway
        .admin_json(Method::GET, "/api/sessions/handoff-idle", 200)
        .await;
    assert_eq!(handoff["provider"], Value::Null);
    assert_eq!(handoff["pendingConfiguration"]["source"], "cli_handoff");
    assert_eq!(handoff["pendingConfiguration"]["cli"], "claude");
    assert_eq!(handoff["pendingConfiguration"]["fresh"], false);
    let fresh = gateway
        .admin_json(Method::GET, "/api/sessions/fresh-idle", 200)
        .await;
    assert_eq!(fresh["provider"], "codex-other");
    assert_eq!(fresh["pendingConfiguration"]["fresh"], true);
    assert_eq!(
        fresh["pendingConfiguration"]["profile"]["provider"],
        Value::Null
    );
    assert_eq!(
        fresh["pendingConfiguration"]["profile"]["model"],
        Value::Null
    );

    // 5. Auto selection whose only remaining candidate no longer exists falls back cleanly to null.
    let deleted_auto = gateway
        .admin_json(
            Method::DELETE,
            "/api/providers/claude/claude-auto?force=1",
            200,
        )
        .await;
    assert_eq!(deleted_auto["ok"], true);
    let auto_row = gateway
        .admin_json(Method::GET, "/api/sessions/auto-dead-sibling", 200)
        .await;
    assert_eq!(auto_row["provider"], Value::Null);
    assert_eq!(auto_row["model"], Value::Null);
    assert_eq!(auto_row["providerSelection"], Value::Null);
}

#[tokio::test]
async fn no_node_session_routes_accept_named_codex_account() {
    const CODEX_ACCOUNT: &str = "0123456789abcdef";
    let gateway = Gateway::start(|root| {
        let codex = root
            .join("home/.multicc/official-accounts/codex")
            .join(CODEX_ACCOUNT);
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("account.json"), r#"{"label":"main"}"#).unwrap();
        fs::write(
            codex.join("auth.json"),
            r#"{"tokens":{"access_token":"fixture-codex-oauth"}}"#,
        )
        .unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"codex-session","kind":"chat","cli":"codex","provider":"codex-official"},
                {"id":"claude-session","kind":"chat","cli":"claude","provider":"claude-official"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let provider = format!("codex-official-{CODEX_ACCOUNT}");
    let catalog = gateway
        .admin(Method::GET, "/api/providers?cli=codex&poll=1")
        .send()
        .await
        .unwrap();
    assert!(json_body(catalog, 200).await["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == provider));

    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/codex-session")
        .json(&json!({"provider":provider,"model":"gpt-6.2-sol","effort":"xhigh"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(saved, 200).await["provider"], provider);

    for (path, invalid) in [
        (
            "/api/sessions/codex-session",
            "codex-official-0000000000000000",
        ),
        ("/api/sessions/claude-session", provider.as_str()),
    ] {
        let rejected = gateway
            .admin(Method::PATCH, path)
            .json(&json!({"provider":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(rejected, 400).await["error"], "invalid provider");
    }

    let created = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind":"chat","cli":"codex","provider":provider,"model":"gpt-6.2-sol"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(created, 200).await["provider"], provider);

    let store = fs::read_to_string(gateway.root.join("data/providers.json")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&store).unwrap()["providers"],
        json!([])
    );
}

#[tokio::test]
async fn no_node_session_routes_and_subagent_defaults_accept_named_claude_account() {
    const CLAUDE_ACCOUNT: &str = "c36444b021720d0c";
    const CODEX_ACCOUNT: &str = "0123456789abcdef";
    let gateway = Gateway::start(|root| {
        let claude_dir = root.join("home/.multicc/official-accounts/claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(
            claude_dir.join(format!("{CLAUDE_ACCOUNT}.json")),
            r#"{"label":"work","access_token":"fixture-claude-oauth"}"#,
        )
        .unwrap();
        let codex = root
            .join("home/.multicc/official-accounts/codex")
            .join(CODEX_ACCOUNT);
        fs::create_dir_all(&codex).unwrap();
        fs::write(codex.join("account.json"), r#"{"label":"main"}"#).unwrap();
        fs::write(
            codex.join("auth.json"),
            r#"{"tokens":{"access_token":"fixture-codex-oauth","account_id":"fixture-acct"}}"#,
        )
        .unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"claude-session","kind":"chat","cli":"claude","provider":"claude-official"},
                {"id":"codex-session","kind":"chat","cli":"codex","provider":"codex-official"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    let claude_provider = format!("claude-official-{CLAUDE_ACCOUNT}");
    let codex_provider = format!("codex-official-{CODEX_ACCOUNT}");

    let catalog = gateway
        .admin(Method::GET, "/api/providers?cli=claude&poll=1")
        .send()
        .await
        .unwrap();
    assert!(json_body(catalog, 200).await["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == claude_provider));

    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/claude-session")
        .json(&json!({"provider":claude_provider,"model":"sonnet"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(saved, 200).await["provider"], claude_provider);

    for (path, invalid) in [
        (
            "/api/sessions/claude-session",
            "claude-official-0000000000000000",
        ),
        ("/api/sessions/codex-session", claude_provider.as_str()),
    ] {
        let rejected = gateway
            .admin(Method::PATCH, path)
            .json(&json!({"provider":invalid}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(rejected, 400).await["error"], "invalid provider");
    }

    let created = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind":"chat","cli":"claude","provider":claude_provider,"model":"sonnet"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(created, 200).await["provider"], claude_provider);

    // Subagent defaults sync should also accept named Claude and Codex official accounts.
    let synced_claude = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "claude",
            "subagent": { "providerId": claude_provider, "model": "haiku" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(synced_claude, 200).await["ok"], true);

    // Named Codex official account is recognized as valid+official (rejected as provider_not_proxyable, not invalid_provider).
    let synced_codex = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "codex",
            "subagent": { "providerId": codex_provider, "model": "gpt-6.2-sol" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(synced_codex, 400).await["code"],
        "provider_not_proxyable"
    );

    let bad_sync = gateway
        .admin(Method::POST, "/api/subagent-defaults/sync")
        .json(&json!({
            "cli": "claude",
            "subagent": { "providerId": "claude-official-0000000000000000", "model": "haiku" },
            "dryRun": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sync.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn no_node_multi_account_clis_codebuddy_key_accounts_vendor_byok_and_gemini_removed() {
    let gateway = Gateway::start(|root| {
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        fs::write(
            root.join("data/directories.json"),
            json!([{"id":"fixture","name":"Fixture","path":repo,"baseBranch":"main"}]).to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/providers.json"),
            json!({
                "providers": [{
                    "id": "prov-anth",
                    "appType": "claude",
                    "name": "Anthropic BYOK",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://byok.example.invalid/anthropic",
                            "ANTHROPIC_AUTH_TOKEN": "sk-byok-secret-1234",
                            "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                        }
                    }
                }],
                "version": 77
            })
            .to_string(),
        )
        .unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {"id":"cc-sess","kind":"chat","cli":"commandcode"},
                {"id":"oc-sess","kind":"chat","cli":"opencode"},
                {"id":"dsh-sess","kind":"chat","cli":"dsh"},
                {"id":"cb-sess","kind":"chat","cli":"codebuddy","cliSessionId":"old-cb-thread"}
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    // 1) commandcode & opencode key accounts can be created, bound to sessions, and cleanly deleted.
    for (cli, sid) in [("commandcode", "cc-sess"), ("opencode", "oc-sess")] {
        let created = gateway
            .admin(Method::POST, &format!("/api/cli-accounts/{cli}"))
            .json(&json!({"label": format!("{cli}-acct"), "apiKey": "sk-cli-key-12345678"}))
            .send()
            .await
            .unwrap();
        let acct_id = json_body(created, 201).await["account"]["id"]
            .as_str()
            .unwrap()
            .to_owned();

        let patched = gateway
            .admin(Method::PATCH, &format!("/api/sessions/{sid}"))
            .json(&json!({"cliAccounts": { cli: acct_id }}))
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(patched, 200).await["cliAccounts"][cli], acct_id);

        let deleted = gateway
            .admin(
                Method::DELETE,
                &format!("/api/cli-accounts/{cli}/{acct_id}"),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(json_body(deleted, 200).await["releasedSessions"], 1);
    }

    // 2) Cross-pool BYOK & opencode-native:* are accepted on vendor CLIs.
    let dsh_patch = gateway
        .admin(Method::PATCH, "/api/sessions/dsh-sess")
        .json(&json!({"provider": "prov-anth"}))
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(dsh_patch, 200).await["provider"], "prov-anth");

    let oc_native = gateway
        .admin(Method::PATCH, "/api/sessions/oc-sess")
        .json(&json!({"provider": "opencode-native:opencode-go"}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(oc_native, 200).await["provider"],
        "opencode-native:opencode-go"
    );

    // 3) WorkBuddy (codebuddy) multi-account: OAuth + API Key + isolated login terminal + delete release.
    let cb_oauth = gateway
        .admin(Method::POST, "/api/codebuddy/accounts")
        .json(&json!({"label": "工作号"}))
        .send()
        .await
        .unwrap();
    let cb_oauth_body = json_body(cb_oauth, 201).await;
    let cb_oauth_id = cb_oauth_body["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(cb_oauth_body["account"]["authType"], "oauth");

    let cb_key = gateway
        .admin(Method::POST, "/api/codebuddy/accounts")
        .json(&json!({"label": "企业号", "apiKey": "cb-enterprise-key-9999"}))
        .send()
        .await
        .unwrap();
    let cb_key_body = json_body(cb_key, 201).await;
    let cb_key_id = cb_key_body["account"]["id"].as_str().unwrap().to_owned();
    assert_eq!(cb_key_body["account"]["authType"], "api_key");
    assert_eq!(cb_key_body["account"]["keyHint"], "…9999");
    assert!(cb_key_body["account"].get("apiKey").is_none());

    // Binding codebuddy account clears old cliSessionId to prevent cross-account transcript collision.
    let cb_patch = gateway
        .admin(Method::PATCH, "/api/sessions/cb-sess")
        .json(&json!({"cliAccounts": {"codebuddy": cb_oauth_id}}))
        .send()
        .await
        .unwrap();
    let cb_patched = json_body(cb_patch, 200).await;
    assert_eq!(cb_patched["cliAccounts"]["codebuddy"], cb_oauth_id);
    assert!(cb_patched["cliSessionId"].is_null());

    // Opening isolated login terminal for the OAuth account succeeds.
    let cb_login = gateway
        .admin(
            Method::POST,
            &format!("/api/codebuddy/accounts/{cb_oauth_id}/login"),
        )
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(cb_login, 200).await["sessionId"],
        "codebuddy-login"
    );

    // Deleting the bound codebuddy account releases the session reference cleanly.
    let cb_del = gateway
        .admin(
            Method::DELETE,
            &format!("/api/codebuddy/accounts/{cb_oauth_id}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(json_body(cb_del, 200).await["releasedSessions"], 1);
    assert_ne!(cb_oauth_id, cb_key_id);

    // 4) Removed gemini CLI is rejected on session creation.
    let gemini_create = gateway
        .admin(Method::POST, "/api/directories/fixture/sessions")
        .json(&json!({"kind": "chat", "cli": "gemini"}))
        .send()
        .await
        .unwrap();
    assert_eq!(gemini_create.status(), reqwest::StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn no_node_session_patch_reports_why_a_provider_selection_is_rejected() {
    let gateway = Gateway::start(|root| {
        fs::write(
            root.join("data/sessions.json"),
            json!([{"id":"s","kind":"chat","cli":"claude","provider":"claude-official"}])
                .to_string(),
        )
        .unwrap();
    })
    .await;

    // 非智能池超 12 条上限：400 必须带上具体原因，而不是一句光秃秃的
    // "invalid provider selection"。
    let oversized: Vec<Value> = (1..=13)
        .map(|i| json!({"providerId":format!("line-{i}"),"cli":"claude"}))
        .collect();
    let rejected = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":oversized
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        json_body(rejected, 400).await["error"],
        "Auto Provider requires 2-12 candidates"
    );

    // 智能池不设上限（2026-12-08 起）：官方「全局智能」预设在装满线路的机器上
    // 会收进 57 条候选，必须能正常落盘。
    let wide: Vec<Value> = (1..=57)
        .map(|i| {
            json!({"providerId":format!("line-{i}"),"cli":"claude","autoModel":true,"effort":"auto"})
        })
        .collect();
    let saved_wide = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":wide,
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved_wide.status(), reqwest::StatusCode::OK);

    // 超过 priority 上限（100）也不拒：按池内顺序截断取前 100，调用方拿着
    // 截断前条数填的 maxAttempts（120）一并容忍。
    let over: Vec<Value> = (1..=120)
        .map(|i| {
            json!({"providerId":format!("line-{i}"),"cli":"claude","autoModel":true,"effort":"auto"})
        })
        .collect();
    let truncated = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto","candidates":over,"maxAttempts":120,
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(truncated.status(), reqwest::StatusCode::OK);
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let session = rows.iter().find(|r| r["id"] == "s").unwrap();
    assert_eq!(
        session["providerSelection"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
    assert_eq!(session["providerSelection"]["maxAttempts"], json!(100));

    // 合法的智能池正常落盘。
    let saved = gateway
        .admin(Method::PATCH, "/api/sessions/s")
        .json(&json!({"providerSelection":{
            "version":1,"mode":"auto",
            "candidates":[
                {"providerId":"line-1","cli":"claude","autoModel":true,"effort":"auto"},
                {"providerId":"line-2","cli":"claude","autoModel":true,"effort":"auto"}
            ],
            "routing":{"version":1,"provider":"smart","tiering":"intelligence"}
        }}))
        .send()
        .await
        .unwrap();
    assert_eq!(saved.status(), reqwest::StatusCode::OK);
    let stored: Value =
        serde_json::from_str(&fs::read_to_string(gateway.root.join("data/sessions.json")).unwrap())
            .unwrap();
    let rows = stored.get("data").unwrap_or(&stored).as_array().unwrap();
    let session = rows.iter().find(|r| r["id"] == "s").unwrap();
    assert_eq!(
        session["providerSelection"]["candidates"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn no_node_auto_provider_routing_test_uses_local_vault() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let verdict = json!({
        "answers": {
            "tier": { "type": "choice", "choice": "t1", "probabilities": { "t1": 0.9, "t2": 0.1 } },
            "complexity": { "type": "score", "score": 0, "probabilities": [0.9, 0.1] }
        },
        "providerMetadata": { "typesafe": { "confidence": { "tier": 0.9, "complexity": 0.9 } } }
    })
    .to_string();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let jev_port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_bg = std::sync::Arc::clone(&seen);
    let stub = tokio::spawn(async move {
        let replies = vec![
            (200u16, verdict),
            (
                401u16,
                r#"{"error":{"message":"Invalid API key <script>"}}"#.to_string(),
            ),
        ];
        for (status, body) in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let split = raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .unwrap_or(raw.len());
            let head = String::from_utf8_lossy(&raw[..split]).to_string();
            let length = head
                .lines()
                .find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            let mut req_body = raw.get(split + 4..).unwrap_or(&[]).to_vec();
            while req_body.len() < length {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                req_body.extend_from_slice(&buf[..n]);
            }
            seen_bg.lock().unwrap().push(format!(
                "{head}\n---\n{}",
                String::from_utf8_lossy(&req_body)
            ));
            let reason = if status == 200 { "OK" } else { "Unauthorized" };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    });

    let gateway = Gateway::start_with_env(
        |_| {},
        &[(
            "MULTICC_ROUTING_TEST_URL",
            format!("http://127.0.0.1:{jev_port}/jev"),
        )],
    )
    .await;

    // 1) OPTIONS returns Allow: POST.
    let opts = gateway
        .admin(Method::OPTIONS, "/api/auto-provider/routing/test")
        .send()
        .await
        .unwrap();
    assert_eq!(opts.status(), 200);
    assert_eq!(
        opts.headers().get("allow").and_then(|v| v.to_str().ok()),
        Some("POST")
    );

    // 2) Invalid routing target is rejected with 400 before touching vault or Jev.
    for bad in [
        json!({ "apiKeyName": "../etc/passwd" }),
        json!({ "gateway": "anthropic" }),
        json!({ "gateway": "custom", "endpoint": "http://jev.example/v1" }),
    ] {
        let resp = gateway
            .admin(Method::POST, "/api/auto-provider/routing/test")
            .json(&bad)
            .send()
            .await
            .unwrap();
        let body = json_body(resp, 400).await;
        assert_eq!(body["code"], "invalid_routing_target");
        assert!(!body.to_string().contains("../etc/passwd"));
    }

    // 3) Missing secret returns jev_key_missing without hitting Jev.
    let missing = gateway
        .admin(Method::POST, "/api/auto-provider/routing/test")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let missing_json = json_body(missing, 200).await;
    assert_eq!(missing_json["ok"], false);
    assert_eq!(missing_json["code"], "jev_key_missing");
    assert!(seen.lock().unwrap().is_empty());

    // 4) Seed VERCEL_API_KEY in the native local vault, then verify 200 tier + 401 rejection.
    let create_secret = gateway
        .admin(Method::POST, "/api/secrets")
        .json(&json!({ "name": "VERCEL_API_KEY", "value": "vck_route_test" }))
        .send()
        .await
        .unwrap();
    assert!(
        create_secret.status().is_success(),
        "seed secret failed: {}",
        create_secret.status()
    );

    let ok_resp = gateway
        .admin(Method::POST, "/api/auto-provider/routing/test")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let ok_json = json_body(ok_resp, 200).await;
    assert_eq!(ok_json["ok"], true);
    assert_eq!(ok_json["tier"], "t1");
    assert!(ok_json["latencyMs"].is_number());

    let reject_resp = gateway
        .admin(Method::POST, "/api/auto-provider/routing/test")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    let reject_json = json_body(reject_resp, 200).await;
    assert_eq!(reject_json["ok"], false);
    assert_eq!(reject_json["code"], "jev_http_401");
    assert_eq!(reject_json["status"], 401);
    assert_eq!(reject_json["detail"], "Invalid API key <script>");

    stub.await.unwrap();
    let recorded = seen.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert!(recorded[0]
        .to_ascii_lowercase()
        .contains("authorization: bearer vck_route_test"));
}

#[tokio::test]
async fn no_node_codex_provider_patch_syncs_rollout_and_clears_missing_thread() {
    let rollout_body = concat!(
        r#"{"timestamp":"2026-12-12T11:51:32.021Z","ordinal":0,"type":"session_meta","payload":{"account_scoped":true,"creator_user_id":"user-1","creator_account_id":"acct-1","id":"thread-sync-1","model_provider":"openai"}}"#,
        "\n",
        r#"{"timestamp":"2026-12-12T11:51:51.783Z","ordinal":1,"type":"event_msg","payload":{"type":"thread_settings_applied","thread_id":"thread-sync-1","thread_settings":{"model":"gpt-6.3-astra","model_provider_id":"openai"}}}"#,
        "\n",
    );
    let gateway = Gateway::start(|root| {
        let providers = json!([
            {
                "id": "codex-managed-1",
                "appType": "codex",
                "apiFormat": "openai_responses",
                "name": "Managed Codex",
                "settingsConfig": {
                    "auth": { "OPENAI_API_KEY": PROVIDER_KEY },
                    "config": "model_provider = \"custom\"\n[model_providers.custom]\nbase_url = \"http://127.0.0.1:1/v1\"\nwire_api = \"responses\"\n"
                }
            }
        ]);
        fs::write(root.join("data/providers.json"), providers.to_string()).unwrap();
        let rollout = root
            .join("home/.codex/sessions/2026/12/12/rollout-2026-12-12T19-51-31-thread-sync-1.jsonl");
        fs::create_dir_all(rollout.parent().unwrap()).unwrap();
        fs::write(&rollout, rollout_body).unwrap();
        fs::write(
            root.join("data/sessions.json"),
            json!([
                {
                    "id": "codex-sync",
                    "kind": "chat",
                    "cli": "codex",
                    "provider": "codex-official",
                    "cliSessionId": "thread-sync-1"
                },
                {
                    "id": "codex-swept",
                    "kind": "chat",
                    "cli": "codex",
                    "provider": "codex-official",
                    "cliSessionId": "thread-swept-gone"
                }
            ])
            .to_string(),
        )
        .unwrap();
    })
    .await;

    // 1) Switching codex-official -> managed migrates rollout and rewrites model_provider.
    let patched = gateway
        .admin(Method::PATCH, "/api/sessions/codex-sync")
        .json(&json!({"provider": "codex-managed-1"}))
        .send()
        .await
        .unwrap();
    let patched_json = json_body(patched, 200).await;
    assert_eq!(patched_json["provider"], "codex-managed-1");
    assert_eq!(patched_json["cliSessionId"], "thread-sync-1");

    let session_homes = gateway.root.join("home/.multicc/codex-session-homes");
    let mut migrated = None;
    for entry in fs::read_dir(&session_homes).unwrap() {
        let candidate = entry
            .unwrap()
            .path()
            .join("sessions/2026/12/12/rollout-2026-12-12T19-51-31-thread-sync-1.jsonl");
        if candidate.is_file() {
            migrated = Some(candidate);
            break;
        }
    }
    let migrated = migrated.expect("expected rollout to be synced into codex-session-homes");
    let lines: Vec<Value> = fs::read_to_string(&migrated)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["payload"]["model_provider"], "multicc_native");
    assert!(lines[0]["payload"].get("creator_user_id").is_none());
    assert_eq!(
        lines[1]["payload"]["thread_settings"]["model_provider_id"],
        "multicc_native"
    );

    // 2) Switching when rollout was swept clears stale cliSessionId instead of failing.
    let swept = gateway
        .admin(Method::PATCH, "/api/sessions/codex-swept")
        .json(&json!({"provider": "codex-managed-1"}))
        .send()
        .await
        .unwrap();
    let swept_json = json_body(swept, 200).await;
    assert_eq!(swept_json["provider"], "codex-managed-1");
    assert!(swept_json["cliSessionId"].is_null());
}
