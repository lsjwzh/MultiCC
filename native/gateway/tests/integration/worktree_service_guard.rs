//! End-to-end `--no-node` integration tests for worktree hibernation protection:
//! 1. `POST`/`PATCH /api/docs-registry` warns when a `service` uses a worktree `cwd`.
//! 2. Worktree hibernation (`POST /api/air/worktrees/reclaim`) skips worktrees
//!    occupied by an active or service-routed registered service.
//! 3. `POST /api/docs-registry/:id/start` auto-thaws a hibernated worktree `cwd`,
//!    and returns a clear 409 error when a missing worktree cannot be thawed.
//! 4. Forced reclaim preserves Mutagen-linked worktrees and skips reclaim if
//!    the sync session list is unavailable or sync initialization holds the lock.

use crate::common;

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "worktree-service-guard-token";
const WORKTREES: &str = ".multicc-worktrees";

struct Response {
    status: u16,
    raw_body: Vec<u8>,
}

impl Response {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.raw_body).into_owned()
    }

    fn json(&self, status: u16) -> Value {
        assert_eq!(self.status, status, "{}", self.text());
        serde_json::from_slice(&self.raw_body)
            .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", self.text()))
    }
}

struct Gateway {
    root: PathBuf,
    home: PathBuf,
    data: PathBuf,
    child: Option<Child>,
    port: u16,
}

#[cfg(windows)]
fn plain_path(path: PathBuf) -> PathBuf {
    use std::path::{Component, Prefix};
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::VerbatimDisk(disk) => {
                let mut plain = PathBuf::from(format!("{}:\\", disk as char));
                plain.extend(components);
                plain
            }
            _ => path,
        },
        _ => path,
    }
}

#[cfg(not(windows))]
fn plain_path(path: PathBuf) -> PathBuf {
    path
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 fixture path")
}

impl Gateway {
    fn new(tag: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "multicc-gateway-wt-svc-{}-{tag}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let root = plain_path(root.canonicalize().unwrap());
        let home = root.join("home");
        let data = root.join("data");
        for dir in [&home, &data] {
            fs::create_dir(dir).unwrap();
        }
        Self {
            root,
            home,
            data,
            child: None,
            port: 0,
        }
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("TMPDIR", &self.root)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.home.join(".gitconfig"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "Worktree Guard Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Worktree Guard Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        for key in ["SystemRoot", "SYSTEMROOT", "windir"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn seed(&self, name: &str, value: &Value) {
        assert!(self.child.is_none());
        fs::write(self.data.join(format!("{name}.json")), value.to_string()).unwrap();
    }

    fn git(&self, cwd: &Path, args: &[&str]) {
        let result = self
            .command("git")
            .current_dir(cwd)
            .args(["-c", "commit.gpgSign=false"])
            .args(args)
            .output()
            .expect("run isolated Git");
        assert!(
            result.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.root.join(name);
        fs::create_dir(&repo).unwrap();
        self.git(&repo, &["init", "-b", "main"]);
        self.git(&repo, &["commit", "--allow-empty", "-m", "baseline"]);
        fs::write(repo.join(".git/info/exclude"), format!("{WORKTREES}/\n")).unwrap();
        repo
    }

    fn checkout(&self, repo: &Path, id: &str) -> PathBuf {
        let path = repo.join(WORKTREES).join(id);
        self.git(
            repo,
            &[
                "worktree",
                "add",
                "-b",
                &format!("multicc/{id}"),
                path_text(&path),
                "main",
            ],
        );
        path
    }

    fn launch(&mut self, mutagen_bin: Option<&Path>) {
        assert!(self.child.is_none());
        let log = fs::File::create(self.root.join("gateway.log")).unwrap();
        let mut command = self.command(GATEWAY_BIN);
        command
            .arg("serve")
            .arg("--cwd")
            .arg(&self.root)
            .args(["--no-node", "--ephemeral-loopback"])
            .env("ACCESS_TOKEN", TOKEN)
            .env("MULTICC_DATA_DIR", &self.data)
            .env("MULTICC_MEMORY_ROOT", self.data.join("memories"))
            .env("MULTICC_HIBERNATION_DISABLED", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if let Some(bin) = mutagen_bin {
            command.env("MULTICC_MUTAGEN_BIN", bin);
        }
        common::configure_gateway_command(&mut command);
        self.child = Some(command.spawn().expect("start standalone Rust gateway"));
        let deadline = Instant::now() + Duration::from_secs(20);
        self.port = loop {
            let log = self.log();
            if let Some(status) = self.child.as_mut().unwrap().try_wait().unwrap() {
                panic!("gateway exited before binding ({status})\n{log}");
            }
            if let Some(port) = log.lines().find_map(|line| {
                let address = line.split_once("listening on 127.0.0.1:")?.1;
                address.split_whitespace().next()?.parse().ok()
            }) {
                break port;
            }
            assert!(Instant::now() < deadline, "gateway did not bind\n{log}");
            thread::sleep(Duration::from_millis(20));
        };
        loop {
            let ready = self.request("GET", "/readyz", None);
            if ready.status == 200 && ready.json(200)["status"] == "ready" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "gateway not ready: {}\n{}",
                ready.text(),
                self.log()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn request(&self, method: &str, url: &str, body: Option<Value>) -> Response {
        let payload = body.map(|body| body.to_string()).unwrap_or_default();
        let content_type = if payload.is_empty() {
            ""
        } else {
            "Content-Type: application/json\r\n"
        };
        let mut socket = TcpStream::connect(("127.0.0.1", self.port)).expect("connect gateway");
        socket
            .set_read_timeout(Some(Duration::from_secs(25)))
            .unwrap();
        write!(
            socket,
            "{method} {url} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nX-Access-Token: {TOKEN}\r\n\
             X-Request-Id: wt-svc-guard\r\nConnection: close\r\n{content_type}Content-Length: {}\r\n\r\n{payload}",
            self.port,
            payload.len()
        )
        .unwrap();
        let mut raw = Vec::new();
        socket.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("missing headers for {method} {url}\n{}", self.log()));
        let head = String::from_utf8_lossy(&raw[..split]);
        let status = head
            .split("\r\n")
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        Response {
            status,
            raw_body: raw[split + 4..].to_vec(),
        }
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            common::terminate_gateway_child(&mut child);
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn worktree_service_warns_guards_hibernation_and_auto_thaws_on_start() {
    let mut gateway = Gateway::new("guard");
    let repo = gateway.repo("proj");
    let session_id = "task-svc-guard";
    let wt = gateway.checkout(&repo, session_id);

    gateway.seed(
        "directories",
        &json!([{
            "id": "dir_proj",
            "name": "proj",
            "path": path_text(&repo),
            "baseBranch": "main"
        }]),
    );
    gateway.seed(
        "sessions",
        &json!([{
            "id": session_id,
            "kind": "chat",
            "dirId": "dir_proj",
            "taskBoundTaskId": "tsk_svc_guard",
            "worktreePath": path_text(&wt),
            "branch": format!("multicc/{session_id}"),
            "workspaceState": "awake",
            "createdAt": "2025-01-01T00:00:00.000Z",
            "lastWorkAt": "2025-01-01T00:00:00.000Z"
        }]),
    );
    gateway.launch(None);

    // Bind a real loopback listener to represent a live service on a worktree cwd.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let svc_port = listener.local_addr().unwrap().port();

    // 1. Registering a service with a worktree cwd succeeds with a warning pointing to main repo.
    let created = gateway
        .request(
            "POST",
            "/api/docs-registry",
            Some(json!({
                "kind": "service",
                "title": "Worktree Demo Service",
                "url": format!("http://127.0.0.1:{svc_port}/"),
                "port": svc_port,
                "startCmd": "sleep 30",
                "cwd": path_text(&wt),
                "sessionId": session_id
            })),
        )
        .json(201);
    let doc_id = created["id"].as_str().expect("created id").to_owned();
    let warning = created["warning"]
        .as_str()
        .expect("worktree service registration should include warning");
    assert!(warning.contains(path_text(&repo)), "{warning}");

    // Refresh probes the listening port so status becomes "up".
    let list = gateway.request("GET", "/api/docs-registry", None).json(200);
    let entry = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == doc_id)
        .expect("registered row");
    assert_eq!(entry["status"], "up");

    // 2. Hibernation reclaim must skip the worktree while the registered service is active.
    let skipped_active = gateway
        .request(
            "POST",
            "/api/air/worktrees/reclaim",
            Some(json!({"dirId": "dir_proj", "force": true})),
        )
        .json(200);
    assert_eq!(skipped_active["hibernated"], 0, "{skipped_active}");
    assert_eq!(skipped_active["skipped"], 1, "{skipped_active}");
    assert!(
        wt.is_dir(),
        "worktree must remain intact while service is up"
    );

    // 3. Stop the port listener and refresh status -> "down", then attach an enabled service route.
    drop(listener);
    let list_down = gateway.request("GET", "/api/docs-registry", None).json(200);
    let entry_down = list_down
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == doc_id)
        .unwrap();
    assert_eq!(entry_down["status"], "down");

    gateway
        .request(
            "PUT",
            "/api/service-routes/wt-demo",
            Some(json!({
                "target": format!("http://127.0.0.1:{svc_port}"),
                "access": "private",
                "enabled": true
            })),
        )
        .json(200);

    let skipped_routed = gateway
        .request(
            "POST",
            "/api/air/worktrees/reclaim",
            Some(json!({"dirId": "dir_proj", "force": true})),
        )
        .json(200);
    assert_eq!(skipped_routed["hibernated"], 0, "{skipped_routed}");
    assert_eq!(skipped_routed["skipped"], 1, "{skipped_routed}");
    assert!(
        wt.is_dir(),
        "worktree must remain intact while an enabled service route targets it"
    );

    // 4. Removing the route allows the stopped worktree service's worktree to hibernate cleanly.
    gateway
        .request("DELETE", "/api/service-routes/wt-demo", None)
        .json(200);
    let reclaimed = gateway
        .request(
            "POST",
            "/api/air/worktrees/reclaim",
            Some(json!({"dirId": "dir_proj", "force": true})),
        )
        .json(200);
    assert_eq!(reclaimed["hibernated"], 1, "{reclaimed}");
    assert!(
        !wt.exists(),
        "worktree should now be detached after hibernation"
    );

    // 5. Starting the service auto-thaws its hibernated worktree and spawns cleanly.
    #[cfg(unix)]
    {
        let started = gateway
            .request(
                "POST",
                &format!("/api/docs-registry/{doc_id}/start"),
                Some(json!({})),
            )
            .json(200);
        assert_eq!(started["status"], "starting", "{started}");
        assert!(wt.is_dir(), "worktree must be auto-thawed before start");
        gateway
            .request(
                "POST",
                &format!("/api/docs-registry/{doc_id}/stop"),
                Some(json!({})),
            )
            .json(200);
    }

    // 6. Patching cwd to the main repo clears the worktree warning.
    let patched = gateway
        .request(
            "PATCH",
            &format!("/api/docs-registry/{doc_id}"),
            Some(json!({"cwd": path_text(&repo)})),
        )
        .json(200);
    assert!(
        patched.get("warning").is_none(),
        "warning should clear once cwd moves to main repo: {patched}"
    );

    // 7. Starting a service pointing at an unrecoverable missing worktree returns 409 with hint.
    #[cfg(unix)]
    {
        let dead_wt = repo.join(WORKTREES).join("task-gone-forever");
        let orphan = gateway
            .request(
                "POST",
                "/api/docs-registry",
                Some(json!({
                    "kind": "service",
                    "title": "Orphan Worktree Service",
                    "url": "http://127.0.0.1:49199/",
                    "port": 49199,
                    "startCmd": "sleep 5",
                    "cwd": path_text(&dead_wt)
                })),
            )
            .json(201);
        let orphan_id = orphan["id"].as_str().unwrap();
        let failed = gateway.request(
            "POST",
            &format!("/api/docs-registry/{orphan_id}/start"),
            Some(json!({})),
        );
        let err = failed.json(409);
        let msg = err["error"].as_str().unwrap_or("");
        assert!(msg.contains("worktree"), "{msg}");
        assert!(msg.contains(path_text(&repo)), "{msg}");
    }
}

#[cfg(unix)]
#[test]
fn forced_reclaim_preserves_worktrees_linked_to_mutagen() {
    use std::os::unix::fs::PermissionsExt;

    let mut gateway = Gateway::new("mutagen");
    let repo = gateway.repo("proj");
    let synced = gateway.checkout(&repo, "task-mutagen");
    let unlinked = gateway.checkout(&repo, "task-unlinked");
    gateway.seed(
        "directories",
        &json!([{"id":"dir_proj", "path":path_text(&repo), "baseBranch":"main"}]),
    );
    let sessions: Vec<Value> = [("task-mutagen", &synced), ("task-unlinked", &unlinked)]
        .into_iter()
        .map(|(id, path)| {
            json!({
                "id":id,
                "kind":"chat",
                "dirId":"dir_proj",
                "taskBoundTaskId":format!("tsk_{id}"),
                "worktreePath":path_text(path),
                "branch":format!("multicc/{id}"),
                "workspaceState":"awake",
                "createdAt":"2025-01-01T00:00:00.000Z",
                "lastWorkAt":"2025-01-01T00:00:00.000Z"
            })
        })
        .collect();
    gateway.seed("sessions", &json!(sessions));

    let data = gateway.home.join(".multicc/mutagen-data");
    fs::create_dir_all(data.join("sessions")).unwrap();
    fs::write(data.join("sessions/sync_fixture"), b"").unwrap();
    let list = data.join("session-list.json");
    let mutagen_bin = gateway.root.join("mutagen");
    fs::write(
        &mutagen_bin,
        "#!/bin/sh\n[ \"$1 $2\" = 'sync list' ] || exit 1\n\
         [ -n \"$MUTAGEN_DISABLE_AUTOSTART\" ] || exit 1\n\
         cat \"$MUTAGEN_DATA_DIRECTORY/session-list.json\"\n",
    )
    .unwrap();
    fs::set_permissions(&mutagen_bin, fs::Permissions::from_mode(0o700)).unwrap();
    // Start with an unusable reply, then provide a state for just one worktree.
    fs::write(&list, b"invalid JSON").unwrap();
    gateway.launch(Some(&mutagen_bin));
    let reclaim = || {
        gateway
            .request(
                "POST",
                "/api/air/worktrees/reclaim",
                Some(json!({"dirId":"dir_proj", "force":true})),
            )
            .json(200)
    };
    let unknown = reclaim();
    assert_eq!(unknown["skipped"], 2, "{unknown}");
    assert_eq!(unknown["hibernated"], 0, "{unknown}");
    assert!(synced.is_dir() && unlinked.is_dir());

    fs::write(
        &list,
        json!([{
            "identifier":"sync_fixture",
            "name":"multicc-fixture",
            "status":"halted-on-root-deletion",
            "paused":false,
            "alpha":{"protocol":"local", "path":path_text(&synced)},
            "beta":{"protocol":"ssh", "path":"/remote/project"}
        }])
        .to_string(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lock = runtime
        .block_on(multicc_core::mutagen_runtime::lock_sync_worktree(
            Some(&gateway.home),
            &unlinked,
            Duration::from_secs(1),
        ))
        .unwrap();
    let locked = reclaim();
    assert_eq!(locked["skipped"], 2, "{locked}");
    assert_eq!(locked["hibernated"], 0, "{locked}");
    assert!(gateway.log().contains("无法获取工作区的 Mutagen 同步锁"));
    assert!(unlinked.is_dir());
    drop(lock);

    let reclaimed = reclaim();
    assert_eq!(reclaimed["skipped"], 1, "{reclaimed}");
    assert_eq!(reclaimed["hibernated"], 1, "{reclaimed}");
    assert!(synced.is_dir());
    assert!(!unlinked.exists());
}
