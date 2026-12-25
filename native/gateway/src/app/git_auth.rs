//! Multi-host Git remote authentication, ephemeral `GIT_ASKPASS` injection,
//! GitHub OAuth Device Flow, and remote repository creation (GitHub / GitLab / Gitee).
//!
//! Routes owned by this module:
//! * `GET|HEAD /api/git/credentials`
//! * `POST /api/git/credentials`
//! * `DELETE /api/git/credentials`
//! * `POST /api/git/credentials/test`
//! * `PUT /api/git/auth/github/config`
//! * `POST /api/git/auth/github/device/start`
//! * `POST /api/git/auth/github/device/poll`

use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::{
    git_credentials::{StoredGitCredential, UpsertGitCredential},
    git_remote::{self, RemoteInfo},
    http_gate::query_value,
};
use serde_json::{json, Value};

use crate::app::express::{self, RequestCtx};
use crate::app::{directory_list, App};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    CredentialsList,
    CredentialsUpsert,
    CredentialsDelete,
    CredentialsTest,
    GithubConfigPut,
    GithubDeviceStart,
    GithubDevicePoll,
    Options { allow: &'static str },
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return None;
    }
    if !parts.first()?.eq_ignore_ascii_case("git") {
        return None;
    }
    let m = method.as_str();
    match parts.as_slice() {
        [_, b] if b.eq_ignore_ascii_case("credentials") => match m {
            "GET" | "HEAD" => Some(Route::CredentialsList),
            "POST" => Some(Route::CredentialsUpsert),
            "DELETE" => Some(Route::CredentialsDelete),
            "OPTIONS" => Some(Route::Options {
                allow: "GET,HEAD,POST,DELETE",
            }),
            _ => None,
        },
        [_, b, c] if b.eq_ignore_ascii_case("credentials") && c.eq_ignore_ascii_case("test") => {
            match m {
                "POST" => Some(Route::CredentialsTest),
                "OPTIONS" => Some(Route::Options { allow: "POST" }),
                _ => None,
            }
        }
        [_, b, c, d]
            if b.eq_ignore_ascii_case("auth")
                && c.eq_ignore_ascii_case("github")
                && d.eq_ignore_ascii_case("config") =>
        {
            match m {
                "PUT" => Some(Route::GithubConfigPut),
                "OPTIONS" => Some(Route::Options { allow: "PUT" }),
                _ => None,
            }
        }
        [_, b, c, d, e]
            if b.eq_ignore_ascii_case("auth")
                && c.eq_ignore_ascii_case("github")
                && d.eq_ignore_ascii_case("device")
                && e.eq_ignore_ascii_case("start") =>
        {
            match m {
                "POST" => Some(Route::GithubDeviceStart),
                "OPTIONS" => Some(Route::Options { allow: "POST" }),
                _ => None,
            }
        }
        [_, b, c, d, e]
            if b.eq_ignore_ascii_case("auth")
                && c.eq_ignore_ascii_case("github")
                && d.eq_ignore_ascii_case("device")
                && e.eq_ignore_ascii_case("poll") =>
        {
            match m {
                "POST" => Some(Route::GithubDevicePoll),
                "OPTIONS" => Some(Route::Options { allow: "POST" }),
                _ => None,
            }
        }
        _ => None,
    }
}

pub async fn handle(app: &App, route: Route, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    match route {
        Route::Options { allow } => super::options(ctx, allow),
        Route::CredentialsList => credentials_list(app, ctx).await,
        Route::CredentialsUpsert => credentials_upsert(app, ctx, body).await,
        Route::CredentialsDelete => credentials_delete(app, ctx, body).await,
        Route::CredentialsTest => credentials_test(app, ctx, body).await,
        Route::GithubConfigPut => github_config_put(app, ctx, body).await,
        Route::GithubDeviceStart => github_device_start(app, ctx, body).await,
        Route::GithubDevicePoll => github_device_poll(app, ctx, body).await,
    }
}

/// Ephemeral `GIT_ASKPASS` bundle created in a private temp directory and deleted on Drop.
struct AskpassGuard {
    dir: PathBuf,
    script: PathBuf,
}

impl AskpassGuard {
    fn create(username: &str, token: &str) -> Result<Self, String> {
        let mut rnd = [0u8; 12];
        getrandom::fill(&mut rnd).map_err(|err| format!("failed to create temp id: {err}"))?;
        let hex: String = rnd.iter().map(|b| format!("{b:02x}")).collect();
        let dir = std::env::temp_dir().join(format!("multicc-askpass-{hex}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|err| format!("failed to create askpass dir: {err}"))?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir(&dir).map_err(|err| format!("failed to create askpass dir: {err}"))?;
        }

        let user_file = dir.join("user");
        let pass_file = dir.join("pass");
        write_secret_file(&user_file, username.as_bytes(), 0o600)?;
        write_secret_file(&pass_file, token.as_bytes(), 0o600)?;

        #[cfg(unix)]
        let (script, content) = (
            dir.join("askpass.sh"),
            "#!/bin/sh\ncase \"$1\" in\n  *Username*|*username*) cat \"$MULTICC_ASKPASS_DIR/user\" ;;\n  *) cat \"$MULTICC_ASKPASS_DIR/pass\" ;;\nesac\n",
        );
        #[cfg(not(unix))]
        let (script, content) = (
            dir.join("askpass.cmd"),
            "@echo off\r\necho %~1 | findstr /I \"Username\" >nul\r\nif %ERRORLEVEL%==0 (\r\n  type \"%MULTICC_ASKPASS_DIR%\\user\"\r\n) else (\r\n  type \"%MULTICC_ASKPASS_DIR%\\pass\"\r\n)\r\n",
        );

        write_secret_file(&script, content.as_bytes(), 0o700)?;
        Ok(Self { dir, script })
    }
}

impl Drop for AskpassGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn write_secret_file(path: &Path, bytes: &[u8], _mode: u32) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(_mode)
            .open(path)
            .map_err(|err| format!("failed to create askpass file: {err}"))?;
        f.write_all(bytes)
            .map_err(|err| format!("failed to write askpass file: {err}"))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes).map_err(|err| format!("failed to write askpass file: {err}"))
    }
}

fn redact_token(text: &str, token: Option<&str>) -> String {
    let Some(tok) = token.filter(|t| t.len() >= 4) else {
        return text.to_owned();
    };
    text.replace(tok, "***")
}

/// Run a Git command with optional ephemeral credential injection.
///
/// When `explicit_cred` is `Some`, uses that credential via a short-lived `GIT_ASKPASS`
/// helper and disables `credential.helper` for this single command so stale OS keychain
/// entries cannot block authentication. When `None`, leaves Git's default credential
/// helpers / SSH agent untouched.
pub(crate) async fn git_run_with_credential(
    cwd: &Path,
    args: &[&str],
    explicit_cred: Option<(&str, &str)>,
) -> Result<String, String> {
    let guard = match explicit_cred {
        Some((user, token)) => Some(AskpassGuard::create(user, token)?),
        None => None,
    };
    let mut cmd = tokio::process::Command::new(multicc_core::git_binary::git_program());
    cmd.current_dir(cwd)
        .args(["--no-optional-locks", "-c", "core.fsmonitor=false"]);
    if guard.is_some() {
        cmd.args(["-c", "credential.helper="]);
    }
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never")
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped());

    if let Some(ref g) = guard {
        cmd.env("GIT_ASKPASS", g.script.as_os_str())
            .env("MULTICC_ASKPASS_DIR", g.dir.as_os_str())
            .env("SSH_ASKPASS", g.script.as_os_str())
            .env("SSH_ASKPASS_REQUIRE", "never");
    }

    let child = cmd.spawn().map_err(|err| format!("无法运行 Git: {err}"))?;
    let out = tokio::time::timeout(Duration::from_secs(120), child.wait_with_output())
        .await
        .map_err(|_| "Git 操作超时".to_owned())?
        .map_err(|err| err.to_string())?;
    let secret = explicit_cred.map(|(_, tok)| tok);
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let message = String::from_utf8_lossy(&out.stderr);
    let cleaned = redact_token(message.trim(), secret);
    if cleaned.is_empty() {
        Err(format!("Git 操作失败 ({})", out.status))
    } else {
        Err(cleaned)
    }
}

/// Run a Git command using the saved MultiCC credential for `remote_url` if one exists
/// (only for HTTP/HTTPS remotes; SSH/local remotes keep default Git behavior).
pub(crate) async fn git_run_for_remote(
    app: &App,
    cwd: &Path,
    remote_url: Option<&str>,
    args: &[&str],
) -> Result<String, String> {
    let cred = match remote_url {
        Some(url) => {
            let info = git_remote::parse_remote_url("origin", url);
            if matches!(info.protocol.as_str(), "http" | "https") {
                app.git_credentials.find_for_remote_url(url).ok().flatten()
            } else {
                None
            }
        }
        None => None,
    };
    let pair = cred
        .as_ref()
        .map(|c| (c.username.as_str(), c.token.as_str()));
    git_run_with_credential(cwd, args, pair).await
}

/// Inspect a repository's remote URL and attach MultiCC credential status metadata.
pub(crate) async fn inspect_repo_remote(
    app: &App,
    repo_path: &Path,
    remote_name: Option<&str>,
) -> Option<(RemoteInfo, Option<StoredGitCredential>)> {
    let name = match remote_name.filter(|s| !s.is_empty()) {
        Some(n) => n.to_owned(),
        None => {
            let remotes = directory_list::git(repo_path, &["remote"])
                .await
                .unwrap_or_default();
            if remotes.lines().any(|r| r == "origin") {
                "origin".to_owned()
            } else {
                remotes.lines().next()?.to_owned()
            }
        }
    };
    let raw_url = directory_list::git(repo_path, &["remote", "get-url", "--", &name]).await?;
    let info = git_remote::parse_remote_url(&name, &raw_url);
    let saved = info
        .origin_key
        .as_deref()
        .and_then(|key| app.git_credentials.find_by_origin(key).ok().flatten());
    Some((info, saved))
}

pub(crate) fn remote_info_json(
    app: &App,
    info: &RemoteInfo,
    saved: Option<&StoredGitCredential>,
) -> Value {
    let device_flow_available =
        info.supports_device_flow && app.git_credentials.github_oauth_client_id().is_some();
    json!({
        "name": info.name,
        "url": info.url,
        "protocol": info.protocol,
        "scheme": info.scheme,
        "host": info.host,
        "port": info.port,
        "originKey": info.origin_key,
        "owner": info.owner,
        "repo": info.repo,
        "provider": info.provider,
        "providerLabel": info.provider_label,
        "tokenUrl": info.token_url,
        "defaultUsername": info.default_username,
        "requiresUsername": info.requires_username,
        "supportsRepoCreate": info.supports_repo_create,
        "supportsDeviceFlow": device_flow_available,
        "httpsEquivalentUrl": info.https_equivalent_url,
        "urlUsername": info.url_username,
        "hasSavedCredential": saved.is_some(),
        "savedUsername": saved.map(|c| c.username.as_str()),
        "savedAuthType": saved.map(|c| c.auth_type.as_str()),
        "savedAccountLogin": saved.and_then(|c| c.account_login.as_deref()),
    })
}

/// Build a structured 400 JSON error body for a failed `git push` or `git pull/sync`.
pub(crate) fn structured_git_error(
    app: &App,
    ctx: &RequestCtx,
    stderr: &str,
    remote: Option<(&RemoteInfo, Option<&StoredGitCredential>)>,
    extra_conflict_files: Option<&[String]>,
) -> Response<Body> {
    let protocol = remote.map(|(info, _)| info.protocol.as_str());
    let kind = git_remote::classify_git_error(stderr, protocol);
    let mut payload = json!({
        "ok": false,
        "code": kind.code(),
        "error": stderr,
        "rawError": stderr,
        "githubDeviceFlowAvailable": app.git_credentials.github_oauth_client_id().is_some(),
    });
    if let Some((info, saved)) = remote {
        payload["remote"] = remote_info_json(app, info, saved);
    }
    if let Some(files) = extra_conflict_files {
        payload["conflictFiles"] = json!(files);
    }
    express::json(ctx, 400, &payload, &[])
}

async fn credentials_list(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let store = app.git_credentials.clone();
    let result = tokio::task::spawn_blocking(move || {
        let credentials = store.list_public()?;
        let github_client_id = store.github_oauth_client_id();
        Ok::<_, String>((credentials, github_client_id))
    })
    .await;
    match result {
        Ok(Ok((credentials, client_id))) => express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "credentials": credentials,
                "presets": git_remote::provider_presets(),
                "githubDeviceFlowAvailable": client_id.is_some(),
                "githubClientId": client_id,
            }),
            &[],
        ),
        Ok(Err(err)) => express::json(ctx, 500, &json!({"ok": false, "error": err}), &[]),
        Err(err) => express::json(
            ctx,
            500,
            &json!({"ok": false, "error": err.to_string()}),
            &[],
        ),
    }
}

fn str_field(body: &Value, key: &str) -> String {
    body.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned()
}

async fn credentials_upsert(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let origin_or_url = {
        let primary = str_field(body, "originKey");
        if !primary.is_empty() {
            primary
        } else {
            let alt = str_field(body, "origin");
            if !alt.is_empty() {
                alt
            } else {
                str_field(body, "remoteUrl")
            }
        }
    };
    let username = str_field(body, "username");
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let note = str_field(body, "note");
    let verify_url = str_field(body, "verifyUrl");
    let should_verify = body.get("verify").and_then(Value::as_bool).unwrap_or(false);

    if should_verify && !verify_url.is_empty() {
        let effective_user = if username.is_empty() {
            git_remote::normalize_http_origin(&origin_or_url)
                .ok()
                .and_then(|(_, scheme, host, port)| {
                    git_remote::detect_provider(&host, &scheme, port).default_username
                })
                .unwrap_or_default()
        } else {
            username.clone()
        };
        if !effective_user.is_empty() && !token.is_empty() {
            let cwd = std::env::temp_dir();
            if let Err(err) = git_run_with_credential(
                &cwd,
                &["ls-remote", "--heads", "--", &verify_url],
                Some((&effective_user, &token)),
            )
            .await
            {
                let info = git_remote::parse_remote_url("origin", &verify_url);
                return structured_git_error(app, ctx, &err, Some((&info, None)), None);
            }
        }
    }

    let store = app.git_credentials.clone();
    let result = tokio::task::spawn_blocking(move || {
        store.upsert(UpsertGitCredential {
            origin_or_url,
            username,
            token,
            auth_type: "token".into(),
            account_login: None,
            note,
        })
    })
    .await;
    match result {
        Ok(Ok(entry)) => express::json(ctx, 200, &json!({"ok": true, "credential": entry}), &[]),
        Ok(Err(err)) => express::json(ctx, 400, &json!({"ok": false, "error": err}), &[]),
        Err(err) => express::json(
            ctx,
            500,
            &json!({"ok": false, "error": err.to_string()}),
            &[],
        ),
    }
}

async fn credentials_delete(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let origin_key =
        multicc_core::quota_routes::query_json(&query_value(&ctx.original_url, "originKey"))
            .and_then(|v| v.as_str().map(|s| s.trim().to_owned()))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| str_field(body, "originKey"));
    if origin_key.trim().is_empty() {
        return express::json(
            ctx,
            400,
            &json!({"ok": false, "error": "originKey required"}),
            &[],
        );
    }
    let store = app.git_credentials.clone();
    let result = tokio::task::spawn_blocking(move || store.delete(&origin_key)).await;
    match result {
        Ok(Ok(removed)) => express::json(ctx, 200, &json!({"ok": true, "removed": removed}), &[]),
        Ok(Err(err)) => express::json(ctx, 400, &json!({"ok": false, "error": err}), &[]),
        Err(err) => express::json(
            ctx,
            500,
            &json!({"ok": false, "error": err.to_string()}),
            &[],
        ),
    }
}

async fn credentials_test(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let remote_url = str_field(body, "remoteUrl");
    if remote_url.is_empty() {
        return express::json(
            ctx,
            400,
            &json!({"ok": false, "error": "remoteUrl required"}),
            &[],
        );
    }
    let token = body
        .get("token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    let username = str_field(body, "username");
    let info = git_remote::parse_remote_url("origin", &remote_url);
    let cwd = std::env::temp_dir();

    let result = if !token.is_empty() {
        let user = if username.is_empty() {
            info.default_username.clone().unwrap_or_default()
        } else {
            username
        };
        git_run_with_credential(
            &cwd,
            &["ls-remote", "--heads", "--", &remote_url],
            Some((&user, &token)),
        )
        .await
    } else {
        git_run_for_remote(
            app,
            &cwd,
            Some(&remote_url),
            &["ls-remote", "--heads", "--", &remote_url],
        )
        .await
    };

    match result {
        Ok(_) => express::json(ctx, 200, &json!({"ok": true, "connected": true}), &[]),
        Err(err) => {
            let saved = info
                .origin_key
                .as_deref()
                .and_then(|k| app.git_credentials.find_by_origin(k).ok().flatten());
            structured_git_error(app, ctx, &err, Some((&info, saved.as_ref())), None)
        }
    }
}

async fn github_config_put(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let raw = body
        .get("githubClientId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let store = app.git_credentials.clone();
    let result =
        tokio::task::spawn_blocking(move || store.save_github_oauth_client_id(raw.as_deref()))
            .await;
    match result {
        Ok(Ok(saved)) => express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "githubClientId": saved,
                "githubDeviceFlowAvailable": app.git_credentials.github_oauth_client_id().is_some(),
            }),
            &[],
        ),
        Ok(Err(err)) => express::json(ctx, 400, &json!({"ok": false, "error": err}), &[]),
        Err(err) => express::json(
            ctx,
            500,
            &json!({"ok": false, "error": err.to_string()}),
            &[],
        ),
    }
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("MultiCC-Git-Auth/1.0")
        .build()
        .map_err(|err| format!("HTTP 客户端初始化失败: {err}"))
}

async fn github_device_start(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let client_id = {
        let passed = str_field(body, "clientId");
        if !passed.is_empty() {
            Some(passed)
        } else {
            app.git_credentials.github_oauth_client_id()
        }
    };
    let Some(client_id) = client_id else {
        return express::json(
            ctx,
            400,
            &json!({
                "ok": false,
                "code": "github_device_flow_unconfigured",
                "error": "尚未配置 GitHub OAuth Client ID，请改用访问令牌（Token）连接，或在 Git 远程认证设置中配置 Client ID",
            }),
            &[],
        );
    };
    let client = match http_client() {
        Ok(c) => c,
        Err(err) => return express::json(ctx, 500, &json!({"ok": false, "error": err}), &[]),
    };
    let scope = {
        let s = str_field(body, "scope");
        if s.is_empty() {
            "repo".to_owned()
        } else {
            s
        }
    };
    let resp = match client
        .post("https://github.com/login/device/code")
        .header("Accept", "application/json")
        .form(&[("client_id", client_id.as_str()), ("scope", scope.as_str())])
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": format!("无法连接 GitHub 授权服务: {err}")}),
                &[],
            );
        }
    };
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": format!("GitHub 授权响应解析失败: {err}")}),
                &[],
            );
        }
    };
    if let Some(err) = data.get("error").and_then(Value::as_str) {
        let desc = data
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or(err);
        return express::json(
            ctx,
            400,
            &json!({"ok": false, "code": err, "error": desc}),
            &[],
        );
    }
    express::json(
        ctx,
        200,
        &json!({
            "ok": true,
            "deviceCode": data["device_code"],
            "userCode": data["user_code"],
            "verificationUri": data["verification_uri"],
            "expiresIn": data["expires_in"],
            "interval": data["interval"],
        }),
        &[],
    )
}

async fn github_device_poll(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let device_code = str_field(body, "deviceCode");
    if device_code.is_empty() {
        return express::json(
            ctx,
            400,
            &json!({"ok": false, "error": "deviceCode required"}),
            &[],
        );
    }
    let client_id = {
        let passed = str_field(body, "clientId");
        if !passed.is_empty() {
            Some(passed)
        } else {
            app.git_credentials.github_oauth_client_id()
        }
    };
    let Some(client_id) = client_id else {
        return express::json(
            ctx,
            400,
            &json!({"ok": false, "code": "github_device_flow_unconfigured", "error": "GitHub OAuth Client ID 未配置"}),
            &[],
        );
    };
    let client = match http_client() {
        Ok(c) => c,
        Err(err) => return express::json(ctx, 500, &json!({"ok": false, "error": err}), &[]),
    };
    let resp = match client
        .post("https://github.com/login/oauth/access_token")
        .header("Accept", "application/json")
        .form(&[
            ("client_id", client_id.as_str()),
            ("device_code", device_code.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ])
        .send()
        .await
    {
        Ok(r) => r,
        Err(err) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": format!("轮询 GitHub 授权失败: {err}")}),
                &[],
            );
        }
    };
    let data: Value = match resp.json().await {
        Ok(v) => v,
        Err(err) => {
            return express::json(
                ctx,
                502,
                &json!({"ok": false, "error": format!("GitHub 授权响应无效: {err}")}),
                &[],
            );
        }
    };
    if let Some(err) = data.get("error").and_then(Value::as_str) {
        let status = match err {
            "authorization_pending" => "pending",
            "slow_down" => "slow_down",
            "expired_token" => "expired",
            "access_denied" => "denied",
            _ => "error",
        };
        return express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "status": status,
                "interval": data.get("interval"),
                "error": data.get("error_description").and_then(Value::as_str).unwrap_or(err),
            }),
            &[],
        );
    }
    let Some(token) = data
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return express::json(
            ctx,
            502,
            &json!({"ok": false, "error": "GitHub 未返回访问令牌"}),
            &[],
        );
    };

    // Best-effort lookup of GitHub login so the UI can show "@username".
    let account_login = match client
        .get("https://api.github.com/user")
        .header("Accept", "application/vnd.github+json")
        .header("Authorization", format!("Bearer {token}"))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r
            .json::<Value>()
            .await
            .ok()
            .and_then(|v| v.get("login").and_then(Value::as_str).map(str::to_owned)),
        _ => None,
    };

    let store = app.git_credentials.clone();
    let token_owned = token.to_owned();
    let saved = tokio::task::spawn_blocking(move || {
        store.upsert(UpsertGitCredential {
            origin_or_url: "https://github.com".into(),
            username: "x-access-token".into(),
            token: token_owned,
            auth_type: "oauth_device".into(),
            account_login,
            note: "GitHub OAuth".into(),
        })
    })
    .await;

    match saved {
        Ok(Ok(cred)) => express::json(
            ctx,
            200,
            &json!({"ok": true, "status": "authorized", "credential": cred}),
            &[],
        ),
        Ok(Err(err)) => express::json(ctx, 500, &json!({"ok": false, "error": err}), &[]),
        Err(err) => express::json(
            ctx,
            500,
            &json!({"ok": false, "error": err.to_string()}),
            &[],
        ),
    }
}

/// Helper to create a remote repository via REST API on GitHub, GitLab (cloud or self-hosted),
/// or Gitee using the saved MultiCC credential for `origin_key`.
pub(crate) async fn create_remote_repo(
    app: &App,
    origin_key: &str,
    repo_name: &str,
    private: bool,
    description: &str,
) -> Result<(String, Option<String>), String> {
    let repo_name = repo_name.trim();
    if repo_name.is_empty()
        || repo_name.len() > 100
        || !repo_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("仓库名称仅支持字母、数字、连字符、下划线和点（1-100 字符）".into());
    }
    let cred = app
        .git_credentials
        .find_by_origin(origin_key)?
        .ok_or_else(|| format!("尚未保存 {origin_key} 的凭据，请先添加认证信息"))?;
    let client = http_client()?;

    match cred.provider.as_str() {
        "github" => {
            let resp = client
                .post("https://api.github.com/user/repos")
                .header("Accept", "application/vnd.github+json")
                .header("Authorization", format!("Bearer {}", cred.token))
                .json(&json!({
                    "name": repo_name,
                    "private": private,
                    "description": description,
                    "auto_init": false,
                }))
                .send()
                .await
                .map_err(|err| format!("连接 GitHub API 失败: {err}"))?;
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .map_err(|err| format!("GitHub API 响应解析失败: {err}"))?;
            if !status.is_success() {
                let msg = body
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("创建 GitHub 仓库失败");
                return Err(format!("GitHub 创建仓库失败 ({status}): {msg}"));
            }
            let clone_url = body
                .get("clone_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "GitHub 未返回 clone_url".to_owned())?
                .to_owned();
            let web_url = body
                .get("html_url")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok((clone_url, web_url))
        }
        "gitlab" => {
            let api_url = format!("{}/api/v4/projects", cred.origin_key.trim_end_matches('/'));
            let visibility = if private { "private" } else { "public" };
            let resp = client
                .post(&api_url)
                .header("PRIVATE-TOKEN", &cred.token)
                .json(&json!({
                    "name": repo_name,
                    "visibility": visibility,
                    "description": description,
                }))
                .send()
                .await
                .map_err(|err| format!("连接 GitLab API 失败: {err}"))?;
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .map_err(|err| format!("GitLab API 响应解析失败: {err}"))?;
            if !status.is_success() {
                let msg = body
                    .get("message")
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "创建 GitLab 仓库失败".into());
                return Err(format!("GitLab 创建仓库失败 ({status}): {msg}"));
            }
            let clone_url = body
                .get("http_url_to_repo")
                .and_then(Value::as_str)
                .ok_or_else(|| "GitLab 未返回 http_url_to_repo".to_owned())?
                .to_owned();
            let web_url = body
                .get("web_url")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok((clone_url, web_url))
        }
        "gitee" => {
            let resp = client
                .post("https://gitee.com/api/v5/user/repos")
                .json(&json!({
                    "access_token": cred.token,
                    "name": repo_name,
                    "private": private,
                    "description": description,
                    "auto_init": false,
                }))
                .send()
                .await
                .map_err(|err| format!("连接 Gitee API 失败: {err}"))?;
            let status = resp.status();
            let body: Value = resp
                .json()
                .await
                .map_err(|err| format!("Gitee API 响应解析失败: {err}"))?;
            if !status.is_success() {
                let msg = body
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("创建 Gitee 仓库失败");
                return Err(format!("Gitee 创建仓库失败 ({status}): {msg}"));
            }
            let html = body
                .get("html_url")
                .and_then(Value::as_str)
                .ok_or_else(|| "Gitee 未返回仓库地址".to_owned())?;
            let clone_url = if html.ends_with(".git") {
                html.to_owned()
            } else {
                format!("{html}.git")
            };
            Ok((clone_url, Some(html.to_owned())))
        }
        other => Err(format!(
            "当前平台（{other}）暂不支持一键建仓，请先在对应平台新建空仓库后粘贴仓库地址绑定"
        )),
    }
}
