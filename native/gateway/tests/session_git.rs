//! Pure-Rust (`--no-node`) integration coverage for the 16 session/git routes:
//!
//!   GET|HEAD /api/sessions/:id/merge-status
//!   GET|HEAD /api/sessions/:id/diff[/files|/file]
//!   POST     /api/sessions/:id/{merge,sync,rebase}
//!   GET|HEAD /api/git/log
//!   GET|HEAD /api/git/commit-files
//!   GET|HEAD /api/git/commit-diff
//!   GET|HEAD /api/git/directory-file-diff
//!   GET|HEAD /api/git/directory-status
//!   GET|HEAD /api/task-board/tasks/:taskId/diff[/files|/file]
//!   POST     /api/task-board/tasks/:taskId/{merge,cleanup-worktree}

mod common;

use std::fs;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Method, Response};
use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "session-git-no-node";

fn unique(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "multicc-gateway-session-git-{}-{tag}-{nanos}",
        std::process::id()
    ))
}

fn git_cmd(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(cwd)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Gateway {
    root: PathBuf,
    child: Child,
    client: Client,
    base: String,
}

impl Gateway {
    async fn start(tag: &str) -> Self {
        let root = unique(tag);
        let home = root.join("home");
        let data = root.join("data");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&data).unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let log = fs::File::create(root.join("gateway.log")).unwrap();
        let mut cmd = Command::new(GATEWAY_BIN);
        cmd.args(["serve", "--cwd"])
            .arg(&root)
            .arg("--no-node")
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("MULTICC_DATA_DIR", &data)
            .env("HOST", "127.0.0.1")
            .env("PORT", port.to_string())
            .env("ACCESS_TOKEN", TOKEN)
            .env("MULTICC_LAN_DISCOVERY", "0")
            .env("MULTICC_HIBERNATION_DISABLED", "1")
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
                cmd.env(key, value);
            }
        }
        common::configure_gateway_command(&mut cmd);
        let child = cmd.spawn().expect("spawn --no-node gateway");
        let mut gateway = Self {
            root,
            child,
            base: format!("http://127.0.0.1:{port}"),
            client: Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Some(status) = gateway.child.try_wait().unwrap() {
                panic!("gateway exited early ({status})\n{}", gateway.log());
            }
            if gateway
                .request(Method::GET, "/readyz")
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                return gateway;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("gateway did not become ready\n{}", gateway.log());
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{path}", self.base))
            .header("x-access-token", TOKEN)
    }

    async fn send(&self, method: Method, path: &str) -> Response {
        self.request(method, path).send().await.unwrap()
    }

    async fn post_json(&self, path: &str, body: &Value) -> Response {
        self.request(Method::POST, path)
            .json(body)
            .send()
            .await
            .unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        common::terminate_gateway_child(&mut self.child);
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[tokio::test]
async fn session_git_directory_log_commit_diff_and_worktree_reads() {
    let gateway = Gateway::start("reads").await;
    let repo = gateway.root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    git_cmd(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("README.md"), "hello\n").unwrap();
    git_cmd(&repo, &["add", "README.md"]);
    git_cmd(&repo, &["commit", "-m", "initial commit"]);
    let head_sha = git_cmd(&repo, &["rev-parse", "HEAD"]);

    // Register directory.
    let dir = gateway
        .post_json(
            "/api/directories",
            &json!({ "name": "Git Repo", "path": repo.to_string_lossy() }),
        )
        .await;
    assert_eq!(dir.status(), 200);
    let dir_id = dir.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Directory status, git log, commit files, and commit diff.
    let status = gateway
        .send(
            Method::GET,
            &format!("/api/git/directory-status?dirId={dir_id}"),
        )
        .await;
    assert_eq!(status.status(), 200);
    let status_json: Value = status.json().await.unwrap();
    assert_eq!(status_json["branch"], "main");
    assert_eq!(status_json["dirtyFiles"], json!([]));

    let log = gateway
        .send(Method::GET, &format!("/api/git/log?dirId={dir_id}&limit=5"))
        .await;
    assert_eq!(log.status(), 200);
    let log_json: Value = log.json().await.unwrap();
    assert!(log_json["commits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["hash"] == head_sha));

    let files = gateway
        .send(
            Method::GET,
            &format!("/api/git/commit-files?dirId={dir_id}&hash={head_sha}"),
        )
        .await;
    assert_eq!(files.status(), 200);
    assert!(files.text().await.unwrap().contains("README.md"));

    let cdiff = gateway
        .send(
            Method::GET,
            &format!("/api/git/commit-diff?dirId={dir_id}&hash={head_sha}&file=README.md"),
        )
        .await;
    assert_eq!(cdiff.status(), 200);
    assert!(cdiff.text().await.unwrap().contains("hello"));

    // Modify README.md and check directory-file-diff.
    fs::write(repo.join("README.md"), "hello\nworld\n").unwrap();
    let fdiff = gateway
        .send(
            Method::GET,
            &format!("/api/git/directory-file-diff?dirId={dir_id}&path=README.md"),
        )
        .await;
    assert_eq!(fdiff.status(), 200);
    assert!(fdiff.text().await.unwrap().contains("world"));

    // Invalid hash is rejected with 400.
    let bad_hash = gateway
        .send(
            Method::GET,
            &format!("/api/git/commit-files?dirId={dir_id}&hash=not-a-hash!"),
        )
        .await;
    assert_eq!(bad_hash.status(), 400);
}

#[tokio::test]
async fn session_git_options_and_head() {
    let gateway = Gateway::start("options").await;

    for (path, expected_allow) in [
        ("/api/sessions/s1/merge-status", "GET,HEAD"),
        ("/api/sessions/s1/diff", "GET,HEAD"),
        ("/api/sessions/s1/diff/files", "GET,HEAD"),
        ("/api/sessions/s1/diff/file", "GET,HEAD"),
        ("/api/sessions/s1/merge", "POST"),
        ("/api/sessions/s1/sync", "POST"),
        ("/api/sessions/s1/rebase", "POST"),
        ("/api/git/log", "GET,HEAD"),
        ("/api/git/commit-files", "GET,HEAD"),
        ("/api/git/commit-diff", "GET,HEAD"),
        ("/api/git/directory-file-diff", "GET,HEAD"),
        ("/api/git/directory-status", "GET,HEAD"),
        ("/api/task-board/tasks/t1/diff/files", "GET,HEAD"),
        ("/api/task-board/tasks/t1/diff/file", "GET,HEAD"),
        ("/api/task-board/tasks/t1/merge", "POST"),
        ("/api/task-board/tasks/t1/cleanup-worktree", "POST"),
    ] {
        let opt = gateway.send(Method::OPTIONS, path).await;
        assert_eq!(opt.status(), 200, "OPTIONS {path}");
        assert_eq!(
            opt.headers().get("allow").and_then(|v| v.to_str().ok()),
            Some(expected_allow),
            "OPTIONS {path}"
        );
    }

    let head = gateway.send(Method::HEAD, "/api/git/log").await;
    assert_eq!(head.bytes().await.unwrap().len(), 0);
}

#[cfg(unix)]
mod standalone_auto_commit {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{client::IntoClientRequest, Message},
    };

    const FAKE_CLAUDE: &str = r#"#!/bin/sh
while IFS= read -r line; do
    case "$line" in
        *'"subtype":"initialize"'*|*'"subtype":"interrupt"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s"}}\n' "$id"
            ;;
        *'"subtype":"mcp_set_servers"'*)
            id=$(printf '%s\n' "$line" | /usr/bin/sed -n 's/.*"request_id":"\([^"]*\)".*/\1/p')
            printf '{"type":"control_response","response":{"subtype":"success","request_id":"%s","response":{"added":[],"removed":[],"errors":{}}}}\n' "$id"
            ;;
        *'"type":"user"'*)
            printf '%s\n' "$line" >> "$HOME/received-prompts.jsonl"
            case "$line" in
                *'write-auto-file'*)
                    printf 'auto committed content\n' > auto_file.txt
                    ;;
                *'write-blocked-file'*)
                    printf 'blocked worktree content\n' > work.txt
                    ;;
                *'write-noauto-file'*)
                    printf 'uncommitted worktree content\n' > dirty_work.txt
                    ;;
                *'advance-main-mid-turn'*)
                    if [ -f "$HOME/main-repo-path.txt" ]; then
                        main_repo=$(cat "$HOME/main-repo-path.txt")
                        printf 'mid-turn main update\n' > "$main_repo/mid_turn.txt"
                        git -C "$main_repo" add mid_turn.txt
                        git -C "$main_repo" commit -m "mid-turn main advance" >/dev/null 2>&1
                    fi
                    ;;
            esac
            printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"text","text":"done"}]}}'
            printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"total_cost_usd":0,"usage":{}}'
            ;;
    esac
done
"#;

    fn git_ok(cwd: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(cwd)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgSign=false",
            ])
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    struct StandaloneGateway {
        dir: PathBuf,
        state: PathBuf,
        repo: PathBuf,
        port: u16,
        child: Child,
    }

    impl StandaloneGateway {
        fn start(tag: &str) -> Self {
            let dir = unique(tag);
            let state = dir.join("state");
            let repo = dir.join("repo");
            fs::create_dir_all(&state).unwrap();
            fs::create_dir_all(&repo).unwrap();
            git_ok(&repo, &["init", "-b", "main"]);
            fs::write(repo.join("README.md"), "init\n").unwrap();
            git_ok(&repo, &["add", "README.md"]);
            git_ok(&repo, &["commit", "-m", "initial"]);
            let repo = repo.canonicalize().unwrap();

            fs::write(
                state.join("directories.json"),
                json!([{"id": "dir-1", "path": repo, "baseBranch": "main"}]).to_string(),
            )
            .unwrap();
            fs::write(state.join("sessions.json"), "[]").unwrap();
            fs::write(
                state.join("main-repo-path.txt"),
                repo.to_string_lossy().as_bytes(),
            )
            .unwrap();

            let binary = dir.join("claude-fixture");
            fs::write(&binary, FAKE_CLAUDE).unwrap();
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();

            let log = fs::File::create(dir.join("gateway.log")).unwrap();
            let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into());
            let mut command = Command::new(GATEWAY_BIN);
            command
                .arg("serve")
                .arg("--cwd")
                .arg(&dir)
                .arg("--no-node")
                .arg("--ephemeral-loopback")
                .env_clear()
                .env("ACCESS_TOKEN", TOKEN)
                .env("PATH", path_env)
                .env("HOME", &state)
                .env("MULTICC_DATA_DIR", &state)
                .env("MULTICC_CLAUDE_BIN", &binary)
                .env("TEST_MAIN_REPO", &repo)
                .env("GIT_AUTHOR_NAME", "Test")
                .env("GIT_AUTHOR_EMAIL", "test@example.com")
                .env("GIT_COMMITTER_NAME", "Test")
                .env("GIT_COMMITTER_EMAIL", "test@example.com")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::from(log));
            common::configure_gateway_command(&mut command);
            let child = command.spawn().expect("spawn standalone gateway");

            let mut gw = Self {
                dir,
                state,
                repo,
                port: 0,
                child,
            };
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                let log_text = fs::read_to_string(gw.dir.join("gateway.log")).unwrap_or_default();
                if let Some(port) = log_text.lines().find_map(|line| {
                    line.split("listening on 127.0.0.1:")
                        .nth(1)?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                }) {
                    gw.port = port;
                    break;
                }
                assert!(
                    gw.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                    "{log_text}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            loop {
                if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", gw.port)) {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    if stream
                        .write_all(
                            b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                        )
                        .is_ok()
                    {
                        let mut reply = Vec::new();
                        let _ = stream.read_to_end(&mut reply);
                        if reply.starts_with(b"HTTP/1.1 200") {
                            break;
                        }
                    }
                }
                assert!(
                    gw.child.try_wait().unwrap().is_none() && Instant::now() < deadline,
                    "{}",
                    fs::read_to_string(gw.dir.join("gateway.log")).unwrap_or_default()
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            gw
        }

        fn send_json(&self, method: &str, path: &str, body: &Value) -> Value {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let payload = body.to_string();
            let req = format!(
                "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let text = String::from_utf8_lossy(&raw);
            let (_, body) = text.split_once("\r\n\r\n").expect("HTTP response");
            serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON: {e}: {text}"))
        }

        fn create_chat_session(&self, auto_commit: bool) -> String {
            self.create_chat_session_with_worktree(auto_commit).0
        }

        fn create_chat_session_with_worktree(&self, auto_commit: bool) -> (String, PathBuf) {
            let created = self.send_json(
                "POST",
                "/api/directories/dir-1/sessions",
                &json!({
                    "kind": "chat",
                    "cli": "claude",
                    "autoCommit": auto_commit,
                    "useWorktree": true,
                }),
            );
            let id = created["id"]
                .as_str()
                .unwrap_or_else(|| panic!("expected session id: {created}"))
                .to_owned();
            let wt = PathBuf::from(
                created["worktreePath"]
                    .as_str()
                    .unwrap_or_else(|| panic!("expected worktreePath: {created}")),
            );
            if !auto_commit {
                let patched = self.send_json(
                    "PATCH",
                    &format!("/api/sessions/{id}"),
                    &json!({ "autoCommit": false }),
                );
                assert_eq!(patched["autoCommit"], json!(false), "{patched}");
            }
            (id, wt)
        }

        fn get_json(&self, path: &str) -> Value {
            let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let req = format!(
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {TOKEN}\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(req.as_bytes()).unwrap();
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).unwrap();
            let text = String::from_utf8_lossy(&raw);
            let (_, body) = text.split_once("\r\n\r\n").expect("HTTP response");
            serde_json::from_str(body).unwrap_or_else(|e| panic!("invalid JSON: {e}: {text}"))
        }
    }

    impl Drop for StandaloneGateway {
        fn drop(&mut self) {
            common::terminate_gateway_child(&mut self.child);
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    async fn read_ws_json(
        gw: &StandaloneGateway,
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        seen: &mut Vec<Value>,
    ) -> Value {
        loop {
            let msg = match tokio::time::timeout(Duration::from_secs(15), socket.next()).await {
                Ok(Some(Ok(msg))) => msg,
                other => {
                    let log = fs::read_to_string(gw.dir.join("gateway.log")).unwrap_or_default();
                    panic!("ws frame failed: {other:?}\nseen={seen:#?}\nlog:\n{log}");
                }
            };
            if let Message::Text(text) = msg {
                let value: Value = serde_json::from_str(&text).expect("json frame");
                seen.push(value.clone());
                return value;
            }
        }
    }

    #[tokio::test]
    async fn standalone_auto_commit_commits_merges_and_invalidates_merge_state() {
        let gw = StandaloneGateway::start("auto-commit-ok");
        let sid = gw.create_chat_session(true);
        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");

        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "write-auto-file",
                    "clientMsgId": "ac-1",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut saw_stream_end = false;
        let mut saw_merge_status = false;
        let mut auto_commit_msg = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && (!saw_stream_end || auto_commit_msg.is_none()) {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "stream_end" {
                saw_stream_end = true;
            } else if frame["type"] == "merge_status" {
                saw_merge_status = true;
            } else if frame["type"] == "system" && frame["subtype"] == "auto_commit" {
                auto_commit_msg = frame["message"].as_str().map(str::to_owned);
            }
        }

        assert!(saw_stream_end, "expected stream_end");
        assert!(saw_merge_status, "expected merge_status broadcast");
        let msg = auto_commit_msg.expect("expected auto_commit system frame");
        assert!(
            msg.contains("自动提交完成") && msg.contains("含本次自动提交"),
            "unexpected auto_commit message: {msg}"
        );

        let received = fs::read_to_string(gw.state.join("received-prompts.jsonl")).unwrap();
        assert!(
            received.contains("[AutoCommit status as of this message]"),
            "expected AUTO_ON context hint in prompt: {received}"
        );

        assert_eq!(
            fs::read_to_string(gw.repo.join("auto_file.txt")).unwrap(),
            "auto committed content\n"
        );
        assert!(git_ok(&gw.repo, &["status", "--porcelain"]).is_empty());

        let status = gw.get_json(&format!("/api/sessions/{sid}/merge-status?refresh=1"));
        assert_eq!(status["mergeReady"], json!(false), "{status}");
        assert_eq!(status["dirty"], json!(false), "{status}");
        assert_eq!(status["ahead"], json!(0), "{status}");
    }

    #[tokio::test]
    async fn standalone_auto_commit_blocks_safely_when_base_is_dirty() {
        let gw = StandaloneGateway::start("auto-commit-blocked");
        let sid = gw.create_chat_session(true);
        fs::write(gw.repo.join("dirty-base.txt"), "do not overwrite\n").unwrap();

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "write-blocked-file",
                    "clientMsgId": "ac-2",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut auto_commit_msg = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && auto_commit_msg.is_none() {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "auto_commit" {
                auto_commit_msg = frame["message"].as_str().map(str::to_owned);
            }
        }

        let msg = auto_commit_msg.expect("expected blocked auto_commit system frame");
        assert!(
            msg.contains("自动提交未合并") && msg.contains("dirty-base.txt"),
            "unexpected blocked message: {msg}"
        );
        assert_eq!(
            fs::read_to_string(gw.repo.join("dirty-base.txt")).unwrap(),
            "do not overwrite\n"
        );
        assert!(
            !gw.repo.join("work.txt").exists(),
            "base repo must not be mutated while dirty"
        );
    }

    #[tokio::test]
    async fn standalone_turn_without_auto_commit_invalidates_merge_status_cache() {
        let gw = StandaloneGateway::start("auto-commit-off");
        let sid = gw.create_chat_session(false);

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let cached = gw.get_json(&format!("/api/sessions/{sid}/merge-status"));
            if cached["loading"] != true {
                assert_eq!(cached["dirty"], json!(false));
                assert_eq!(cached["mergeReady"], json!(false));
                break;
            }
            assert!(Instant::now() < deadline, "cache probe never settled");
            std::thread::sleep(Duration::from_millis(30));
        }

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "write-noauto-file",
                    "clientMsgId": "ac-3",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "stream_end" {
                break;
            }
        }

        let received = fs::read_to_string(gw.state.join("received-prompts.jsonl")).unwrap();
        assert!(
            !received.contains("[AutoCommit status as of this message]"),
            "unexpected AUTO_ON hint when autoCommit is false: {received}"
        );
        assert!(!gw.repo.join("dirty_work.txt").exists());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut refreshed = Value::Null;
        while Instant::now() < deadline {
            refreshed = gw.get_json(&format!("/api/sessions/{sid}/merge-status"));
            if refreshed["dirty"] == true && refreshed["mergeReady"] == true {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(refreshed["dirty"], json!(true), "{refreshed}");
        assert_eq!(refreshed["mergeReady"], json!(true), "{refreshed}");
    }

    async fn materialize_session_worktree(
        gw: &StandaloneGateway,
        sid: &str,
        wt: &Path,
        socket: &mut tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        seen: &mut Vec<Value>,
    ) {
        if wt.exists() {
            return;
        }
        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "materialize-worktree",
                    "clientMsgId": "materialize-1",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            let frame = read_ws_json(gw, socket, seen).await;
            if frame["type"] == "stream_end" {
                break;
            }
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let frame = read_ws_json(gw, socket, seen).await;
            if frame["type"] == "session_queue" && frame["state"] == "idle" {
                break;
            }
        }
        assert!(
            wt.exists(),
            "expected worktree to materialize for {sid} at {}",
            wt.display()
        );
    }

    #[tokio::test]
    async fn standalone_merge_status_triggers_background_ff_only_and_skips_ahead() {
        let gw = StandaloneGateway::start("auto-sync-ff");
        let (sid, wt) = gw.create_chat_session_with_worktree(false);

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }
        materialize_session_worktree(&gw, &sid, &wt, &mut socket, &mut seen).await;

        // Advance main by 1 commit while worktree is clean and ahead == 0.
        fs::write(gw.repo.join("main_v2.txt"), "from main\n").unwrap();
        git_ok(&gw.repo, &["add", "main_v2.txt"]);
        git_ok(&gw.repo, &["commit", "-m", "main v2"]);
        let main_head = git_ok(&gw.repo, &["rev-parse", "HEAD"]);

        // Single-session merge-status returns immediately and triggers background ff-only.
        let _ = gw.get_json(&format!("/api/sessions/{sid}/merge-status?refresh=1"));

        let deadline = Instant::now() + Duration::from_secs(10);
        let mut saw_synced_merge_status = false;
        while Instant::now() < deadline && !saw_synced_merge_status {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            assert!(
                !(frame["type"] == "system" && frame["subtype"] == "auto_sync"),
                "background ff-only must stay silent without chat spam: {frame}"
            );
            if frame["type"] == "merge_status" && frame["mergeState"]["behind"] == json!(0) {
                saw_synced_merge_status = true;
            }
        }
        assert!(
            saw_synced_merge_status,
            "expected merge_status broadcast with behind=0"
        );
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), main_head);
        assert_eq!(
            fs::read_to_string(wt.join("main_v2.txt")).unwrap(),
            "from main\n"
        );

        // Now diverge: 1 local commit on worktree and 1 new commit on main.
        fs::write(wt.join("local.txt"), "local\n").unwrap();
        git_ok(&wt, &["add", "local.txt"]);
        git_ok(&wt, &["commit", "-m", "local work"]);
        let wt_head_before = git_ok(&wt, &["rev-parse", "HEAD"]);

        fs::write(gw.repo.join("main_v3.txt"), "v3\n").unwrap();
        git_ok(&gw.repo, &["add", "main_v3.txt"]);
        git_ok(&gw.repo, &["commit", "-m", "main v3"]);

        let diverged = gw.get_json(&format!("/api/sessions/{sid}/merge-status?refresh=1"));
        assert_eq!(diverged["ahead"], json!(1), "{diverged}");
        assert_eq!(diverged["behind"], json!(1), "{diverged}");

        // Viewing merge-status must NEVER rebase a branch with ahead > 0.
        tokio::time::sleep(Duration::from_millis(250)).await;
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), wt_head_before);
        assert!(!wt.join("main_v3.txt").exists());
    }

    #[tokio::test]
    async fn standalone_turn_start_auto_rebases_clean_ahead_and_injects_notice() {
        let gw = StandaloneGateway::start("auto-sync-rebase");
        let (sid, wt) = gw.create_chat_session_with_worktree(false);

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }
        materialize_session_worktree(&gw, &sid, &wt, &mut socket, &mut seen).await;

        // Diverge cleanly: feature.txt in worktree, main_v2.txt on main.
        fs::write(wt.join("feature.txt"), "feat\n").unwrap();
        git_ok(&wt, &["add", "feature.txt"]);
        git_ok(&wt, &["commit", "-m", "worktree feat"]);

        fs::write(gw.repo.join("main_v2.txt"), "main v2\n").unwrap();
        git_ok(&gw.repo, &["add", "main_v2.txt"]);
        git_ok(&gw.repo, &["commit", "-m", "main v2"]);
        let main_head = git_ok(&gw.repo, &["rev-parse", "HEAD"]);

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "hello-after-rebase",
                    "clientMsgId": "as-rb-1",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut saw_stream_end = false;
        let mut saw_merge_status = false;
        let mut auto_sync_msg = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && (!saw_stream_end || auto_sync_msg.is_none()) {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "stream_end" {
                saw_stream_end = true;
            } else if frame["type"] == "merge_status" && frame["mergeState"]["behind"] == json!(0) {
                saw_merge_status = true;
            } else if frame["type"] == "system" && frame["subtype"] == "auto_sync" {
                auto_sync_msg = frame["message"].as_str().map(str::to_owned);
            }
        }

        assert!(saw_stream_end, "expected stream_end");
        assert!(saw_merge_status, "expected merge_status behind=0");
        let msg = auto_sync_msg.expect("expected auto_sync system message");
        assert!(
            msg.contains("已自动 rebase 到 main") && msg.contains("+1"),
            "unexpected auto_sync notice: {msg}"
        );

        let received = fs::read_to_string(gw.state.join("received-prompts.jsonl")).unwrap();
        assert!(
            received.contains("[Worktree auto-sync]") && received.contains("rebase"),
            "expected [Worktree auto-sync] context notice in prompt: {received}"
        );
        git_ok(&wt, &["merge-base", "--is-ancestor", &main_head, "HEAD"]);
        assert_eq!(
            fs::read_to_string(wt.join("main_v2.txt")).unwrap(),
            "main v2\n"
        );
        assert_eq!(
            fs::read_to_string(wt.join("feature.txt")).unwrap(),
            "feat\n"
        );
    }

    #[tokio::test]
    async fn standalone_turn_start_conflict_rolls_back_and_completes_turn() {
        let gw = StandaloneGateway::start("auto-sync-conflict");
        let (sid, wt) = gw.create_chat_session_with_worktree(false);

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }
        materialize_session_worktree(&gw, &sid, &wt, &mut socket, &mut seen).await;

        // Conflicting edits on README.md.
        fs::write(wt.join("README.md"), "worktree version\n").unwrap();
        git_ok(&wt, &["add", "README.md"]);
        git_ok(&wt, &["commit", "-m", "wt readme"]);
        let wt_head_before = git_ok(&wt, &["rev-parse", "HEAD"]);

        fs::write(gw.repo.join("README.md"), "main version\n").unwrap();
        git_ok(&gw.repo, &["add", "README.md"]);
        git_ok(&gw.repo, &["commit", "-m", "main readme"]);

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "hello-with-conflict",
                    "clientMsgId": "as-cf-1",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut saw_stream_end = false;
        let mut conflict_msg = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && (!saw_stream_end || conflict_msg.is_none()) {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "stream_end" {
                saw_stream_end = true;
            } else if frame["type"] == "system" && frame["subtype"] == "auto_sync" {
                conflict_msg = frame["message"].as_str().map(str::to_owned);
            }
        }

        assert!(
            saw_stream_end,
            "turn must not be blocked by rebase conflict"
        );
        let msg = conflict_msg.expect("expected conflict auto_sync system notice");
        assert!(
            msg.contains("发现冲突，已无损回滚"),
            "unexpected conflict message: {msg}"
        );
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), wt_head_before);
        assert!(git_ok(&wt, &["status", "--porcelain"]).is_empty());
        assert_eq!(
            fs::read_to_string(wt.join("README.md")).unwrap(),
            "worktree version\n"
        );
    }

    #[tokio::test]
    async fn standalone_post_turn_noop_fast_forwards_when_main_advanced_mid_turn() {
        let gw = StandaloneGateway::start("auto-sync-post-turn");
        let (sid, wt) = gw.create_chat_session_with_worktree(false);

        let req = format!("ws://127.0.0.1:{}/ws/chat?session={sid}", gw.port)
            .into_client_request()
            .unwrap();
        let (mut socket, _) = connect_async(req).await.expect("ws connect");
        let mut seen = Vec::new();
        loop {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "system" && frame["subtype"] == "init" {
                break;
            }
        }

        socket
            .send(Message::Text(
                json!({
                    "type": "user_message",
                    "taskShell": true,
                    "text": "advance-main-mid-turn",
                    "clientMsgId": "as-pt-1",
                })
                .to_string()
                .into(),
            ))
            .await
            .unwrap();

        let mut saw_stream_end = false;
        let mut saw_synced_merge_status = false;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline && (!saw_stream_end || !saw_synced_merge_status) {
            let frame = read_ws_json(&gw, &mut socket, &mut seen).await;
            if frame["type"] == "stream_end" {
                saw_stream_end = true;
            } else if frame["type"] == "merge_status" && frame["mergeState"]["behind"] == json!(0) {
                saw_synced_merge_status = true;
            }
        }

        assert!(saw_stream_end, "expected stream_end");
        assert!(
            saw_synced_merge_status,
            "expected post-turn ff-only to publish merge_status behind=0"
        );
        let main_head = git_ok(&gw.repo, &["rev-parse", "HEAD"]);
        assert_eq!(git_ok(&wt, &["rev-parse", "HEAD"]), main_head);
        assert_eq!(
            fs::read_to_string(wt.join("mid_turn.txt")).unwrap(),
            "mid-turn main update\n"
        );
    }
}
