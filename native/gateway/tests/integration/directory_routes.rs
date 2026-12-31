//! Public directory, onboarding and layout routes against the Rust gateway.
//! Each process has its own HOME, data files and loopback port. Git fixtures
//! supply real repositories and use the same isolated identity as the server.

use crate::common;

use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::Message};

const GATEWAY_BIN: &str = env!("CARGO_BIN_EXE_multicc-gateway");
const TOKEN: &str = "directory-fixture-token";
const JSON: &str = "application/json; charset=utf-8";
const HTML: &str = "text/html; charset=utf-8";
const WORKTREES: &str = ".multicc-worktrees";

struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    raw_body: Vec<u8>,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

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

fn plain_path(path: PathBuf) -> PathBuf {
    multicc_core::git_binary::strip_windows_verbatim(&path).into_owned()
}

fn path_text(path: &Path) -> &str {
    path.to_str().expect("UTF-8 fixture path")
}

fn query_path(path: &Path) -> String {
    url::form_urlencoded::Serializer::new(String::new())
        .append_pair("path", path_text(path))
        .finish()
}

impl Gateway {
    fn new(tag: &str) -> Self {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "multicc-gateway-directory-{}-{tag}-{stamp}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let root = plain_path(root.canonicalize().unwrap());
        let home = root.join("home");
        let data = root.join("data");
        for directory in [&home, &data, &root.join("empty-path")] {
            fs::create_dir(directory).unwrap();
        }
        let gateway = Self {
            root,
            home,
            data,
            child: None,
            port: 0,
        };
        // A previously persisted empty table is distinct from first boot.
        gateway.seed("directories", &json!([]));
        gateway
    }

    fn start(tag: &str) -> Self {
        let mut gateway = Self::new(tag);
        gateway.launch(false, false);
        gateway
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
            .env("GIT_AUTHOR_NAME", "Directory Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
            .env("GIT_COMMITTER_NAME", "Directory Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid");
        for key in ["SystemRoot", "SYSTEMROOT", "windir"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
    }

    fn launch(&mut self, empty_path: bool, delete_orphans: bool) {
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
            .env(
                "MULTICC_WORKTREE_ORPHAN_DELETE",
                if delete_orphans { "1" } else { "0" },
            )
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log));
        if empty_path {
            // Windows env keys are case-insensitive: drop the inherited `Path`
            // so the override really hides Git.
            command.env_remove("Path");
            command.env("PATH", self.root.join("empty-path"));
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
            let ready = self.get("/readyz");
            if ready.status == 200 && ready.json(200)["status"] == "ready" {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "gateway did not become ready: {}\n{}",
                ready.text(),
                self.log()
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            common::terminate_gateway_child(&mut child);
        }
    }

    fn restart(&mut self) {
        self.stop();
        self.launch(false, false);
    }

    fn log(&self) -> String {
        fs::read_to_string(self.root.join("gateway.log")).unwrap_or_default()
    }

    fn seed(&self, name: &str, value: &Value) {
        assert!(self.child.is_none(), "live records belong to the gateway");
        fs::write(self.data.join(format!("{name}.json")), value.to_string()).unwrap();
    }

    fn state(&self, name: &str) -> Value {
        let value: Value =
            serde_json::from_slice(&fs::read(self.data.join(format!("{name}.json"))).unwrap())
                .unwrap();
        match value.get("data") {
            Some(data) if value.get("__multiccSchema").is_some() => data.clone(),
            _ => value,
        }
    }

    fn mkdir(&self, name: &str) -> PathBuf {
        let path = self.root.join(name);
        fs::create_dir(&path).unwrap();
        path
    }

    fn git(&self, cwd: &Path, args: &[&str]) -> String {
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
        String::from_utf8(result.stdout).unwrap().trim().to_owned()
    }

    fn repo(&self, name: &str) -> PathBuf {
        let repo = self.mkdir(name);
        self.git(&repo, &["init", "-b", "main"]);
        self.git(
            &repo,
            &["commit", "--allow-empty", "-m", "fixture baseline"],
        );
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

    fn register(&self, path: &Path, name: &str) -> Value {
        self.post(
            "/api/directories",
            json!({"name":name,"path":path,"create":true}),
        )
        .json(200)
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
             X-Request-Id: directory-fixture\r\nConnection: close\r\n{content_type}Content-Length: {}\r\n\r\n{payload}",
            self.port, payload.len()
        ).unwrap();
        let mut raw = Vec::new();
        socket.read_to_end(&mut raw).unwrap();
        let split = raw
            .windows(4)
            .position(|bytes| bytes == b"\r\n\r\n")
            .unwrap_or_else(|| {
                panic!(
                    "missing response headers for {method} {url}\n{}",
                    self.log()
                )
            });
        let head = String::from_utf8_lossy(&raw[..split]);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let headers = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        Response {
            status,
            headers,
            raw_body: raw[split + 4..].to_vec(),
        }
    }

    fn get(&self, path: &str) -> Response {
        self.request("GET", path, None)
    }

    fn post(&self, path: &str, body: Value) -> Response {
        self.request("POST", path, Some(body))
    }

    fn directory(&self, id: &str) -> Value {
        self.get("/api/directories")
            .json(200)
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
            .unwrap()
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn key_order(text: &str, keys: &[&str]) {
    let mut at = 0;
    for key in keys {
        let needle = format!("\"{key}\"");
        let start = text[at..]
            .find(needle.as_str())
            .unwrap_or_else(|| panic!("missing or out-of-order key {key}: {text}"));
        at += start + needle.len();
    }
}

fn directory_rows(path: &Path) -> Value {
    json!([{"id":"d1","name":"One","path":path,"baseBranch":"main",
        "createdAt":"2026-01-01T00:00:00.000Z","gitInitialized":true}])
}

fn shell_record(id: &str, path: &Path, kind: &str) -> Value {
    json!({"id":id,"dirId":"d1","kind":kind,"cli":"claude","workspaceState":"awake",
        "worktreePath":path,"branch":format!("multicc/{id}"),"createdAt":"2026-01-01T00:00:00.000Z"})
}

#[test]
fn options_literals_and_head_reach_rust_routes() {
    let gateway = Gateway::start("routing");
    for (path, allow) in [
        ("/api/fs/list", "GET,HEAD"),
        ("/api/directories", "GET,HEAD,POST"),
        ("/api/onboarding/sample-workspace", "POST"),
        ("/api/directories/order", "PUT,PATCH,DELETE"),
        ("/api/directories/d1", "PATCH,DELETE"),
        ("/api/directories/d1/push", "POST"),
        ("/api/directories/d1/uncommitted", "GET,HEAD"),
        ("/api/directories/d1/commit", "POST"),
        ("/api/ui-layout", "GET,HEAD"),
        ("/api/ui-layout/dir-order", "PUT"),
        ("/api/ui-layout/session-order/d1", "PUT"),
    ] {
        let response = gateway.request("OPTIONS", path, None);
        assert_eq!(response.status, 200, "{path}: {}", response.text());
        assert_eq!(response.header("allow"), Some(allow), "{path}");
        assert_eq!(response.header("content-type"), Some(HTML), "{path}");
        assert_eq!(response.text(), allow, "{path}");
    }
    for path in ["/api/FS/List", "/api/fs/list/", "/api/Fs/list/"] {
        assert_eq!(gateway.get(path).json(200)["base"], json!(gateway.home));
    }
    for path in ["/api/fs/list//", "/API/fs/list"] {
        assert_ne!(gateway.get(path).status, 200, "{path}");
    }
    for path in ["/api/directories", "/api/fs/list", "/api/ui-layout"] {
        let head = gateway.request("HEAD", path, None);
        let get = gateway.get(path);
        assert_eq!(head.status, 200, "{path}");
        assert_eq!(head.header("content-type"), Some(JSON), "{path}");
        assert_eq!(
            head.header("content-length"),
            get.header("content-length"),
            "{path}"
        );
        assert!(head.raw_body.is_empty(), "{path}");
    }
}

#[test]
fn browse_rejects_home_and_ancestors_and_reports_missing_parents() {
    let gateway = Gateway::start("browse");
    for directory in [
        gateway.home.as_path(),
        gateway.root.as_path(),
        gateway.root.ancestors().last().unwrap(),
    ] {
        let response = gateway.get(&format!("/api/fs/list?{}", query_path(directory)));
        assert_eq!(response.json(200)["selectable"], false, "{directory:?}");
        key_order(
            &response.text(),
            &["base", "parent", "selectable", "entries"],
        );
    }
    let sibling = gateway.mkdir("home2");
    assert_eq!(
        gateway
            .get(&format!("/api/fs/list?{}", query_path(&sibling)))
            .json(200)["selectable"],
        true,
    );
    let missing = gateway.root.join("gone");
    assert_eq!(
        gateway
            .get(&format!(
                "/api/fs/list?{}",
                query_path(&missing.join("prefix"))
            ))
            .json(200),
        json!({"base":missing,"parent":null,"selectable":false,"entries":[]}),
    );
}

#[test]
fn browse_filters_prefixes_and_caps_the_rust_order() {
    let gateway = Gateway::start("browse-filter");
    let root = gateway.mkdir("entries");
    for name in ["alpha", "beta", ".hidden", "-draft", "_draft"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join("afile"), "not a directory").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("beta"), root.join("alink")).unwrap();
    let browse = |path: &Path| {
        gateway
            .get(&format!("/api/fs/list?{}", query_path(path)))
            .json(200)
    };
    let answer = browse(&root.join("a"));
    let expected = if cfg!(unix) {
        vec!["alink", "alpha"]
    } else {
        vec!["alpha"]
    };
    let names = |answer: &Value| {
        answer["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["name"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&answer), expected);
    assert_eq!(answer["base"], json!(root));
    assert_eq!(answer["parent"], json!(gateway.root));
    assert_eq!(names(&browse(&root.join(".h"))), vec![".hidden"]);
    // This ASCII punctuation pair is portable to case-insensitive filesystems.
    // en-US localeCompare orders underscore before hyphen; Rust compares the
    // lowercased names lexically and emits the hyphen first.
    let names_all = names(&browse(&root));
    assert_eq!(&names_all[..2], &["-draft", "_draft"]);
    assert!(!names_all
        .iter()
        .any(|name| name == ".hidden" || name == "afile"));

    for index in (0..203).rev() {
        fs::create_dir(root.join(format!("z{index:03}"))).unwrap();
    }
    assert_eq!(
        names(&browse(&root.join("z"))),
        (0..200)
            .map(|index| format!("z{index:03}"))
            .collect::<Vec<_>>(),
    );
}

#[test]
fn registers_and_updates_atomically_then_reads_the_same_state_after_restart() {
    let mut gateway = Gateway::start("register-update");
    let source = gateway.root.join("new");
    let absent = gateway.post("/api/directories", json!({"name":"New","path":source}));
    assert_eq!(
        absent.json(400),
        json!({"code":"invalid","error":format!("path does not exist: {}", source.display())}),
    );
    assert!(!source.exists());
    let refused = gateway.post(
        "/api/directories",
        json!({"name":"Home","path":"~","create":true}),
    );
    assert_eq!(
        refused.json(400),
        json!({"code":"invalid","error":"不允许选择 $HOME 或更高层目录"}),
    );
    let original = gateway.register(&source, "  New  ");
    let id = original["id"].as_str().unwrap();
    let url = format!("/api/directories/{id}");
    assert_eq!(original["name"], "New");
    assert_eq!(original["gitInitialized"], true);
    assert_eq!(
        gateway.git(&source, &["log", "-1", "--format=%s"]),
        "chore: initialize repository"
    );
    assert!(fs::read_to_string(source.join(".git/info/exclude"))
        .unwrap()
        .lines()
        .any(|line| line == format!("{WORKTREES}/")));
    let duplicate = gateway.post("/api/directories", json!({"name":"Other","path":source}));
    assert!(duplicate.json(400)["error"]
        .as_str()
        .unwrap()
        .contains("New"));

    let bad_path = gateway.root.join("missing");
    let refused = gateway.request(
        "PATCH",
        &url,
        Some(json!({"name":"not saved","path":bad_path})),
    );
    assert_eq!(
        refused.json(400)["error"],
        format!("path does not exist: {}", bad_path.display())
    );
    assert_eq!(gateway.directory(id)["name"], "New");
    assert_eq!(gateway.directory(id)["path"], json!(source));

    let moved = gateway.mkdir("moved");
    let updated = gateway
        .request(
            "PATCH",
            &url,
            Some(json!({"name":"Updated","path":moved,"rolePrompt":"  be nice  "})),
        )
        .json(200);
    assert_eq!(updated["path"], json!(moved));
    assert_eq!(updated["rolePrompt"], "be nice");
    assert_eq!(updated["id"], id);
    assert!(moved.join(".git").is_dir());
    let too_long = gateway.request(
        "PATCH",
        &url,
        Some(json!({"rolePrompt":"🙂".repeat(20_001)})),
    );
    assert_eq!(
        too_long.json(400)["error"],
        "rolePrompt too long (max 40000)"
    );
    assert_eq!(gateway.directory(id)["rolePrompt"], "be nice");
    gateway.restart();
    assert_eq!(gateway.directory(id)["name"], "Updated");
    assert_eq!(gateway.directory(id)["path"], json!(moved));
    assert_eq!(gateway.directory(id)["rolePrompt"], "be nice");
    assert_eq!(
        gateway
            .request("PATCH", &url, Some(json!({"rolePrompt":null})))
            .json(200)["rolePrompt"],
        Value::Null,
    );
}

#[test]
fn native_routes_answer_without_a_compatibility_host_or_git() {
    let mut gateway = Gateway::new("no-compat");
    let repo = gateway.mkdir("legacy-directory");
    gateway.seed("directories", &directory_rows(&repo));
    gateway.launch(true, false);

    let response = gateway.get("/api/directories");
    assert_eq!(response.header("content-type"), Some(JSON));
    let rows = response.json(200);
    assert_eq!(
        rows[0]["pushState"],
        json!({"available":false,"hasRemote":false,"ahead":0,"behind":0,"dirty":0,
            "reason":"not-a-git-repository"}),
    );
    key_order(
        &response.text(),
        &[
            "available",
            "hasRemote",
            "ahead",
            "behind",
            "dirty",
            "reason",
        ],
    );
    assert_eq!(
        gateway.get("/api/fs/list").json(200)["base"],
        json!(gateway.home)
    );
    assert_eq!(gateway.get("/api/ui-layout").json(200)["ok"], true);

    let new = gateway.mkdir("git-unavailable");
    let refused = gateway.post("/api/directories", json!({"name":"Unavailable","path":new}));
    assert_eq!(refused.header("content-type"), Some(JSON));
    let body = refused.json(400);
    assert_eq!(body["code"], "invalid");
    assert_eq!(body["fix"], "fix-git-missing");
    assert_eq!(
        gateway
            .get("/api/directories")
            .json(200)
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(!new.join(".git").exists());

    for (method, path) in [
        ("PATCH", "/api/directories/missing"),
        ("DELETE", "/api/directories/missing"),
        ("POST", "/api/directories/missing/push"),
        ("GET", "/api/directories/missing/uncommitted"),
        ("POST", "/api/directories/missing/commit"),
    ] {
        assert_eq!(
            gateway.request(method, path, None).json(404),
            json!({"code":"not_found","error":"directory not found"}),
        );
    }
}

#[test]
fn readiness_error_uses_the_ops_terminal_remediation_without_registering() {
    let gateway = Gateway::start("git-remediation");
    let path = gateway.mkdir("broken-exclude");
    gateway.git(&path, &["init", "-b", "main"]);
    let exclude = path.join(".git/info/exclude");
    if exclude.exists() {
        fs::remove_file(&exclude).unwrap();
    }
    fs::create_dir_all(&exclude).unwrap();
    let refusal = gateway.post("/api/directories", json!({"name":"Refused","path":path}));
    let body = refusal.json(400);
    assert_eq!(body["code"], "invalid");
    assert_eq!(body["fix"], "open-ops-terminal");
    assert_eq!(gateway.get("/api/directories").json(200), json!([]));
    assert_eq!(gateway.state("directories"), json!([]));

    fs::remove_dir(exclude).unwrap();
    assert_eq!(
        gateway.register(&path, "After repair")["baseBranch"],
        "main"
    );
}

#[test]
fn sample_workspace_reuses_the_record_and_preserves_user_files() {
    let mut gateway = Gateway::start("sample");
    let first = gateway.post("/api/onboarding/sample-workspace", json!({}));
    let answer = first.json(200);
    assert_eq!(answer["reused"], false);
    assert_eq!(answer["sample"], true);
    key_order(
        &first.text(),
        &[
            "id",
            "name",
            "path",
            "createdAt",
            "sample",
            "reused",
            "createdFiles",
        ],
    );
    let id = answer["id"].as_str().unwrap();
    let path = Path::new(answer["path"].as_str().unwrap());
    let created = answer["createdFiles"].as_array().unwrap();
    for file in ["README.md", "index.html", "styles.css", "TASKS.md"] {
        assert!(created.contains(&json!(file)), "{created:?}");
        assert!(path.join(file).is_file());
    }
    assert_eq!(
        gateway.git(path, &["rev-parse", "--is-inside-work-tree"]),
        "true"
    );
    fs::write(path.join("README.md"), "user text\n").unwrap();
    fs::remove_file(path.join("styles.css")).unwrap();
    gateway.restart();

    let reused = gateway
        .post("/api/onboarding/sample-workspace", json!({}))
        .json(200);
    assert_eq!(reused["id"], id);
    assert_eq!(reused["reused"], true);
    assert_eq!(reused["createdFiles"], json!(["styles.css"]));
    assert_eq!(
        fs::read_to_string(path.join("README.md")).unwrap(),
        "user text\n"
    );
    assert!(path.join("styles.css").is_file());
}

#[test]
fn directory_list_reads_counts_and_git_refs_with_the_existing_key_order() {
    let mut gateway = Gateway::new("dir-annotations");
    let repo = gateway.repo("project");
    let base = gateway.git(&repo, &["rev-parse", "HEAD"]);
    let tree = gateway.git(&repo, &["rev-parse", "HEAD^{tree}"]);
    let remote_only = gateway.git(
        &repo,
        &["commit-tree", &tree, "-p", &base, "-m", "remote change"],
    );
    gateway.git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            path_text(&gateway.root.join("remote")),
        ],
    );
    gateway.git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", &remote_only],
    );
    gateway.git(&repo, &["branch", "--set-upstream-to=origin/main"]);
    for message in ["local one", "local two"] {
        gateway.git(&repo, &["commit", "--allow-empty", "-m", message]);
    }
    for name in ["one.txt", "two.txt", "three.txt"] {
        fs::write(repo.join(name), "untracked\n").unwrap();
    }
    gateway.seed("directories", &directory_rows(&repo));
    gateway.seed(
        "sessions",
        &json!([
            {"id":"codex-row","dirId":"d1","cli":"codex","kind":"chat"},
            {"id":"default-row","dirId":"d1","cli":"","kind":""},
        ]),
    );
    gateway.launch(false, false);

    let response = gateway.get("/api/directories");
    let body = response.json(200);
    assert_eq!(body.as_array().unwrap().len(), 1);
    key_order(
        &response.text(),
        &["id", "name", "path", "createdAt", "counts", "pushState"],
    );
    let counts = body[0]["counts"].as_object().unwrap();
    assert_eq!(counts.len(), 26);
    for (key, count) in counts {
        assert_eq!(
            *count,
            json!(u8::from(key == "claude_terminal" || key == "codex_chat")),
            "{key}"
        );
    }
    let state = &body[0]["pushState"];
    key_order(
        &state.to_string(),
        &[
            "available",
            "hasRemote",
            "branch",
            "remote",
            "remoteBranch",
            "upstream",
            "upstreamConfigured",
            "remoteBranchExists",
            "ahead",
            "behind",
            "dirty",
        ],
    );
    assert_eq!(state["upstream"], "origin/main");
    assert_eq!(state["ahead"], 2);
    assert_eq!(state["behind"], 1);
    assert_eq!(state["dirty"], 3);
}

#[test]
fn order_literal_wins_and_layout_prunes_against_persisted_records() {
    let mut gateway = Gateway::new("layout-order");
    let first = gateway.mkdir("first");
    let second = gateway.mkdir("second");
    gateway.seed(
        "directories",
        &json!([
            {"id":"d1","name":"One","path":first},
            {"id":"d2","name":"Two","path":second},
        ]),
    );
    gateway.seed(
        "sessions",
        &json!([
            {"id":"s1","dirId":"d1","kind":"terminal","cli":"claude"},
            {"id":"s2","dirId":"d1","kind":"terminal","cli":"claude"},
        ]),
    );
    gateway.seed(
        "ui-layout",
        &json!({
            "__multiccSchema":true,"data":{
                "dirOrder":["d2","gone","d1","x".repeat(201)],
                "sessionOrder":{"d1":["s2","ghost","s1"],"gone":["s1"]},
                "updatedAt":"2026-01-05T00:00:00.000Z","junk":true,
            }
        }),
    );
    gateway.launch(false, false);
    let original = gateway.get("/api/ui-layout");
    assert_eq!(
        original.json(200)["layout"],
        json!({"dirOrder":["d2","d1"],"sessionOrder":{"d1":["s2","s1"]},
            "updatedAt":"2026-01-05T00:00:00.000Z"}),
    );
    key_order(&original.text(), &["dirOrder", "sessionOrder", "updatedAt"]);

    let sorted = gateway.request(
        "PUT",
        "/api/directories/order",
        Some(json!({"ids":["d2","ghost","d2","d1"]})),
    );
    assert_eq!(sorted.json(200), json!({"ok":true,"ids":["d2","d1"]}));
    let missing = gateway.request("PATCH", "/api/directories/order", Some(json!({"name":"x"})));
    assert_eq!(
        missing.json(404),
        json!({"code":"not_found","error":"directory not found"})
    );

    let write = gateway
        .request(
            "PUT",
            "/api/ui-layout/dir-order",
            Some(json!({"order":["d1","gone","d1","d2"]})),
        )
        .json(200);
    assert_eq!(write["layout"]["dirOrder"], json!(["d1", "d2"]));
    let saved = gateway.state("ui-layout");
    assert_eq!(saved["dirOrder"], json!(["d1", "d2"]));
    assert!(saved["updatedAt"].as_str().unwrap().ends_with('Z'));
    let clear = gateway.request(
        "PUT",
        "/api/ui-layout/session-order/d1",
        Some(json!({"order":[]})),
    );
    assert_eq!(clear.json(200)["layout"]["sessionOrder"], json!({}));
    assert_eq!(
        gateway
            .request(
                "PUT",
                "/api/ui-layout/session-order/missing",
                Some(json!({"order":["s1"]}))
            )
            .json(404),
        json!({"error":"directory not found"}),
    );
    assert_eq!(
        gateway
            .request(
                "PUT",
                "/api/ui-layout/dir-order",
                Some(json!({"order":"d1"}))
            )
            .json(400),
        json!({"error":"order must be an array of directory ids"}),
    );
    gateway.restart();
    assert_eq!(gateway.get("/api/directories").json(200)[0]["id"], "d2");
    assert_eq!(
        gateway.get("/api/ui-layout").json(200)["layout"]["sessionOrder"],
        json!({})
    );
}

#[test]
fn parameters_are_decoded_and_neighboring_claims_keep_their_methods() {
    let mut gateway = Gateway::new("params");
    let repo = gateway.mkdir("project");
    gateway.seed(
        "directories",
        &json!([{"id":"dir-1","name":"One","path":repo}]),
    );
    gateway.launch(false, false);
    assert_eq!(
        gateway
            .request(
                "PATCH",
                "/api/directories/dir%2D1",
                Some(json!({"rolePrompt":"x"}))
            )
            .json(200)["id"],
        "dir-1",
    );
    assert_eq!(
        gateway
            .request(
                "PATCH",
                "/api/directories/dir%2",
                Some(json!({"rolePrompt":"x"}))
            )
            .json(400)["code"],
        "request_error",
    );
    for (path, method) in [
        ("/api/directories/dir-1/sessions", "POST"),
        ("/api/directories/dir-1/workspace", "GET"),
        ("/api/directories/dir-1/memo", "GET"),
        ("/api/directories/dir-1/memo/send", "POST"),
        ("/api/directories/dir-1/events", "GET"),
    ] {
        let response = gateway.request("OPTIONS", path, None);
        assert_eq!(response.status, 200, "{path}: {}", response.text());
        assert!(
            response
                .header("allow")
                .unwrap()
                .split(',')
                .any(|item| item.trim() == method),
            "{path}"
        );
    }
    assert_ne!(gateway.get("/api/directories/dir-1").status, 200);
    assert_ne!(
        gateway
            .request("PATCH", "/api/directories/dir-1/extra", Some(json!({})))
            .status,
        200,
    );
}

#[test]
fn push_commit_and_uncommitted_use_git_and_append_directory_events() {
    let gateway = Gateway::start("git-routes");
    let repo = gateway.repo("project");
    fs::write(repo.join("a.txt"), "first\n").unwrap();
    gateway.git(&repo, &["add", "a.txt"]);
    gateway.git(&repo, &["commit", "-m", "tracked file"]);
    let dir = gateway.register(&repo, "Git");
    let id = dir["id"].as_str().unwrap();
    let url = format!("/api/directories/{id}");
    let event_file = gateway.data.join("events").join(format!("{id}.jsonl"));
    let events = || {
        fs::read_to_string(&event_file)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>()
    };

    let refused = gateway.post(&format!("{url}/push"), json!({}));
    assert_eq!(
        refused.json(400),
        json!({"code":"invalid","error":"未设置 remote"})
    );
    assert!(!event_file.exists());
    let remote = gateway.mkdir("bare");
    gateway.git(&remote, &["init", "--bare", "-b", "main"]);
    gateway.git(&repo, &["remote", "add", "origin", path_text(&remote)]);
    gateway.git(&repo, &["push", "-u", "origin", "main"]);

    fs::write(repo.join("a.txt"), "changed\n").unwrap();
    fs::write(repo.join("b.txt"), "untracked\n").unwrap();
    let uncommitted = gateway.get(&format!("{url}/uncommitted")).json(200);
    assert_eq!(
        uncommitted["files"],
        json!([{"status":" M","path":"a.txt"},{"status":"??","path":"b.txt"}]),
    );
    let response = gateway.post(&format!("{url}/commit"), json!({"message":"chore: tidy"}));
    let committed = response.json(200);
    assert_eq!(committed["committed"], true);
    assert_eq!(committed["pushState"]["ahead"], 1);
    key_order(&response.text(), &["ok", "committed", "pushState"]);
    assert_eq!(
        gateway.git(&repo, &["log", "-1", "--format=%s"]),
        "chore: tidy"
    );
    let first = events();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0]["type"], "committed");
    assert_eq!(first[0]["detail"], "提交 1 个未提交改动");
    assert!(first[0]["ts"].is_number());

    assert_eq!(
        gateway.post(&format!("{url}/commit"), json!({})).json(200)["committed"],
        false
    );
    assert_eq!(events(), first);
    let pushed = gateway.post(&format!("{url}/push"), json!({})).json(200);
    assert_eq!(pushed["pushed"], true);
    assert_eq!(pushed["before"]["ahead"], 1);
    assert_eq!(pushed["after"]["ahead"], 0);
    assert_eq!(
        gateway.git(&remote, &["rev-parse", "refs/heads/main"]),
        gateway.git(&repo, &["rev-parse", "HEAD"]),
    );
    assert_eq!(events()[1]["type"], "pushed");
    assert_eq!(events()[1]["detail"], "1 个提交 → origin/main");
    assert_eq!(
        gateway.post(&format!("{url}/push"), json!({})).json(200)["pushed"],
        false
    );
    assert_eq!(events()[2]["detail"], "无待推送提交");

    fs::rename(repo.join(".git"), gateway.root.join("moved-git")).unwrap();
    let refused = gateway.get(&format!("{url}/uncommitted")).json(400);
    assert_eq!(refused["code"], "invalid");
    assert!(refused["error"]
        .as_str()
        .unwrap()
        .contains("not a git repository"));
    assert_eq!(
        gateway.post(&format!("{url}/push"), json!({})).json(400),
        json!({"code":"invalid","error":"当前目录没有可推送的分支"}),
    );
    assert_eq!(events().len(), 3);
}

#[tokio::test]
async fn directory_delete_refuses_a_connected_session_and_leaves_it_usable() {
    let mut gateway = Gateway::new("connected-delete");
    let repo = gateway.repo("project");
    let live = gateway.checkout(&repo, "live");
    let idle = gateway.checkout(&repo, "idle");
    gateway.seed("directories", &directory_rows(&repo));
    gateway.seed(
        "sessions",
        &json!([
            shell_record("live", &live, "chat"),
            shell_record("idle", &idle, "terminal"),
        ]),
    );
    gateway.launch(false, false);

    let ticket = gateway
        .post("/api/auth/ws-ticket", json!({"path":"/ws/chat"}))
        .json(200);
    let url = format!(
        "ws://127.0.0.1:{}/ws/chat?session=live&ticket={}",
        gateway.port,
        ticket["ticket"].as_str().unwrap(),
    );
    let (mut socket, upgrade) = tokio::time::timeout(Duration::from_secs(8), connect_async(url))
        .await
        .expect("chat upgrade timed out")
        .expect("upgrade native chat");
    assert_eq!(upgrade.status(), 101);
    let initialized = tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(message) = socket.next().await {
            if let Message::Text(text) = message.unwrap() {
                let frame: Value = serde_json::from_str(text.as_str()).unwrap();
                if frame["type"] == "system" && frame["subtype"] == "init" {
                    return frame;
                }
            }
        }
        panic!("chat closed before subscription");
    })
    .await
    .expect("chat init timed out");
    assert_eq!(initialized["session_id"], "live");
    let detail = gateway.get("/api/sessions/live").json(200);
    assert_eq!(detail["active"], true);
    assert!(detail["clients"].as_u64().unwrap() >= 1);

    let refused = gateway
        .request("DELETE", "/api/directories/d1", None)
        .json(400);
    assert_eq!(
        refused,
        json!({"code":"invalid","error":"directory has 2 session(s); pass ?force=1 to delete them too",
            "sessions":["live","idle"]}),
    );
    assert_eq!(gateway.directory("d1")["name"], "One");
    assert!(live.is_dir());
    assert!(idle.is_dir());
    socket
        .send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(message) = socket.next().await {
            if let Message::Text(text) = message.unwrap() {
                if serde_json::from_str::<Value>(text.as_str()).unwrap()["type"] == "pong" {
                    return;
                }
            }
        }
        panic!("chat closed after refusal");
    })
    .await
    .expect("chat did not answer after refusal");
}

fn task_checkout(tag: &str) -> (Gateway, PathBuf, String, String) {
    let gateway = Gateway::start(tag);
    let repo = gateway.repo("项目 with spaces");
    let dir = gateway.register(&repo, "Project");
    let created = gateway
        .post(
            "/api/air/tasks",
            json!({
                "dirId":dir["id"], "title":"Backup retry", "clientMsgId":"retry-1"
            }),
        )
        .json(200);
    let task = created["taskId"].as_str().unwrap().to_owned();
    let session = created["sessionId"].as_str().unwrap().to_owned();
    gateway.checkout(&repo, &session);
    (gateway, repo, task, session)
}

#[test]
fn task_delete_keeps_the_barrier_only_after_removal_starts() {
    let (mut gateway, repo, task, session) = task_checkout("task-lock");
    let wt = repo.join(WORKTREES).join(&session);
    let url = format!("/api/task-board/tasks/{task}");
    let branch = format!("multicc/{session}");

    // Mismatched registration is rejected before any removal.
    gateway.git(&wt, &["checkout", "--detach", "HEAD"]);
    let refused = gateway.request("DELETE", &url, None).json(409);
    assert_eq!(refused["error"], "task_workspace_unverifiable");
    assert_ne!(
        gateway.state("task_board")["tasks"][&task]["deleting"],
        true
    );
    assert!(wt.exists());
    gateway.git(&wt, &["checkout", &branch]);

    // A locked ref fails *after* Git has removed the checkout.
    let lock = repo.join(".git/refs/heads").join(format!("{branch}.lock"));
    fs::write(&lock, "lock the ref").unwrap();
    let partial = gateway.request("DELETE", &url, None).json(409);
    assert_eq!(partial["error"], "task_workspace_unverifiable");
    assert!(!wt.exists());
    assert_eq!(
        gateway.state("task_board")["tasks"][&task]["deleting"],
        true
    );
    fs::remove_file(lock).unwrap();

    // A subsequent backup failure must preserve the earlier operation's barrier.
    gateway.restart();
    let backups = repo.join(".git/multicc-backups");
    fs::write(&backups, "block backup directory creation").unwrap();
    let retry = gateway
        .request("DELETE", &url, Some(json!({"force":true})))
        .json(409);
    assert_eq!(retry["error"], "task_workspace_backup_failed");
    assert_eq!(
        gateway.state("task_board")["tasks"][&task]["deleting"],
        true
    );
    fs::remove_file(backups).unwrap();
    assert_eq!(
        gateway.request("DELETE", &url, None).json(200)["deleted"],
        true
    );
}

#[test]
fn failed_task_backup_releases_the_delete_barrier_and_allows_retry() {
    let (gateway, repo, task, session) = task_checkout("task-backup");
    let wt = repo.join(WORKTREES).join(&session);
    let url = format!("/api/task-board/tasks/{task}");
    let file = wt.join("子目录").join("keep me.txt");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, "untracked content").unwrap();
    let branch = format!("refs/heads/multicc/{session}");
    let original = gateway.git(&repo, &["rev-parse", &branch]);
    let backups = repo.join(".git/multicc-backups");
    fs::write(&backups, "block backup directory creation").unwrap();
    let refused = gateway.request("DELETE", &url, None).json(409);
    assert_eq!(refused["error"], "task_workspace_dirty");
    let failed = gateway
        .request("DELETE", &url, Some(json!({"force":true})))
        .json(409);
    assert_eq!(
        failed["error"],
        "task_workspace_backup_failed",
        "{}",
        gateway.log()
    );
    let board = gateway.state("task_board");
    assert_eq!(board["tasks"][&task]["id"], task);
    assert_ne!(board["tasks"][&task]["deleting"], true);
    assert_eq!(fs::read_to_string(&file).unwrap(), "untracked content");
    assert_eq!(gateway.git(&repo, &["rev-parse", &branch]), original);
    gateway.get(&format!("/api/sessions/{session}")).json(200);

    fs::remove_file(&backups).unwrap();
    let deleted = gateway
        .request("DELETE", &url, Some(json!({"force":true})))
        .json(200);
    assert_eq!(deleted["deleted"], true);
    assert!(!wt.exists());
    let backup = fs::read_dir(backups)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::read_to_string(backup.join("untracked/子目录/keep me.txt")).unwrap(),
        "untracked content"
    );
    let bundle = backup.join("repository.bundle");
    gateway.git(&repo, &["bundle", "verify", path_text(&bundle)]);
    let refs = gateway.git(&repo, &["bundle", "list-heads", path_text(&bundle)]);
    assert!(refs.starts_with(&format!("{original} refs/multicc/backups/{session}/")));
}

#[test]
fn forced_session_delete_backs_up_staged_working_and_untracked_files() {
    let mut gateway = Gateway::new("session-backup");
    let repo = gateway.repo("项目 with spaces");
    let wt = gateway.checkout(&repo, "owner");
    let row = shell_record("owner", &wt.canonicalize().unwrap(), "terminal");
    gateway.seed("directories", &directory_rows(&repo));
    gateway.seed("sessions", &json!([row]));
    fs::write(wt.join("work.txt"), "staged").unwrap();
    gateway.git(&wt, &["add", "work.txt"]);
    fs::write(wt.join("work.txt"), "working").unwrap();
    fs::write(wt.join("新 file.txt"), "extra").unwrap();
    gateway.launch(false, false);
    let deleted = gateway
        .request("DELETE", "/api/sessions/owner?force=1", None)
        .json(200);
    let reference = deleted["backup"]["ref"].as_str().unwrap();
    assert!(!wt.exists());
    for (object, content) in [
        ("^:work.txt", "staged"),
        (":work.txt", "working"),
        (":新 file.txt", "extra"),
    ] {
        assert_eq!(
            gateway.git(&repo, &["show", &format!("{reference}{object}")]),
            content
        );
    }
    assert!(gateway.git(&repo, &["status", "--porcelain"]).is_empty());
    assert!(!fs::read_dir(repo.join(".git"))
        .unwrap()
        .flatten()
        .any(|entry| entry
            .file_name()
            .to_string_lossy()
            .starts_with("multicc-session-backup-")));
}

#[test]
fn shared_checkout_blocks_forced_deletion_across_path_spellings() {
    let mut gateway = Gateway::new("shared");
    let repo = gateway.repo("project");
    let wt = gateway.checkout(&repo, "owner");
    let owner = shell_record("owner", &wt.canonicalize().unwrap(), "terminal");
    let peer = shell_record("peer", &wt, "terminal");
    gateway.seed("directories", &directory_rows(&repo));
    gateway.seed("sessions", &json!([owner, peer]));
    gateway.launch(false, false);
    let result = gateway
        .request("DELETE", "/api/sessions/owner?force=1", None)
        .json(409);
    assert_eq!(result["code"], "shell_workspace_referenced");
    assert!(wt.is_dir());
    gateway.get("/api/sessions/owner").json(200);
}

#[test]
fn forced_delete_retains_parent_during_git_cleanup_failure_and_retries_after_restart() {
    let mut gateway = Gateway::start("delete-recovery");
    let repo = gateway.repo("project");
    let directory = gateway.register(&repo, "Recoverable");
    let id = directory["id"].as_str().unwrap();
    let url = format!("/api/directories/{id}");
    let joined = gateway
        .post(
            &format!("{url}/sessions"),
            json!({"kind":"terminal","cli":"claude","label":"pending-checkout-cleanup"}),
        )
        .json(200);
    let session = joined["id"].as_str().unwrap();
    let worktree = repo.join(WORKTREES).join(session);
    assert_eq!(
        plain_path(PathBuf::from(joined["worktreePath"].as_str().unwrap())),
        worktree
    );
    assert!(worktree.is_dir());
    fs::write(worktree.join("untracked.txt"), "keep this after retry\n").unwrap();
    // A file at the backup parent makes directory creation fail regardless of
    // the test user's permissions. The real Git worktree remains untouched.
    let backup_parent = repo.join(".git/multicc-backups");
    fs::write(&backup_parent, "block backup directory creation").unwrap();
    let refused = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(400);
    assert_eq!(refused["ok"], false);
    assert_eq!(refused["code"], "session_cleanup_pending");
    assert_eq!(refused["sessionRemoved"], true);
    assert_eq!(
        refused["error"],
        "session deleted, resource cleanup pending"
    );
    assert_eq!(gateway.directory(id)["name"], "Recoverable");
    assert!(gateway
        .directory(id)
        .get("_pendingSessionCleanup")
        .is_none());

    let sessions = gateway.state("sessions");
    assert!(!sessions
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == session));
    let dirs = gateway.state("directories");
    let directory = dirs
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(
        directory["_pendingSessionCleanup"][session]["checkout"]["path"],
        joined["worktreePath"]
    );
    assert!(worktree.join("untracked.txt").is_file());

    gateway.restart();
    assert_eq!(gateway.directory(id)["name"], "Recoverable");
    gateway.get(&format!("/api/sessions/{session}")).json(404);
    let pending = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(400);
    assert_eq!(pending["code"], "session_cleanup_pending");
    assert_eq!(gateway.directory(id)["name"], "Recoverable");

    fs::remove_file(&backup_parent).unwrap();
    let completed = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(200);
    assert_eq!(completed, json!({"ok":true,"removedSessions":0}));
    assert!(!worktree.exists());
    let branch = format!("refs/heads/multicc/{session}");
    assert!(gateway
        .git(&repo, &["for-each-ref", "--format=%(refname)", &branch])
        .is_empty());
    let refs = gateway.git(
        &repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/multicc/backups/{session}/"),
        ],
    );
    assert_eq!(refs.lines().count(), 1);
    let operation = refs.rsplit('/').next().unwrap();
    assert_eq!(
        fs::read_to_string(
            backup_parent
                .join(operation)
                .join("untracked/untracked.txt")
        )
        .unwrap(),
        "keep this after retry\n",
    );
    gateway.restart();
    assert!(!gateway
        .state("directories")
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == id));
    assert!(!gateway
        .get("/api/directories")
        .json(200)
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == id));
    assert_eq!(
        gateway.request("DELETE", &url, None).json(404)["code"],
        "not_found"
    );
}

#[test]
fn orphan_scanner_removes_an_unclaimed_checkout_and_preserves_record_claims() {
    let mut gateway = Gateway::new("orphans");
    let repo = gateway.repo("project");
    let current = gateway.checkout(&repo, "current");
    let retained = gateway.checkout(&repo, "retired");
    let orphan = gateway.checkout(&repo, "orphan");
    gateway.seed("directories", &directory_rows(&repo));
    let mut session = shell_record("current", &current, "terminal");
    session["retiredWorktrees"] = json!([{"worktreePath":retained,"branch":"multicc/retired"}]);
    gateway.seed("sessions", &json!([session]));
    gateway.launch(false, true);

    // The real daemon's first sweep is scheduled 45 seconds after startup.
    // Observing an eligible peer disappear proves the sweep actually ran.
    let deadline = Instant::now() + Duration::from_secs(65);
    let registered = |path: &Path| {
        gateway
            .git(&repo, &["worktree", "list", "--porcelain"])
            .lines()
            .filter_map(|line| line.strip_prefix("worktree "))
            .any(|listed| Path::new(listed) == path)
    };
    while orphan.exists() || registered(&orphan) {
        assert!(
            Instant::now() < deadline,
            "eligible orphan was never removed\n{}",
            gateway.log()
        );
        thread::sleep(Duration::from_millis(125));
    }
    for owned in [&current, &retained] {
        assert!(owned.is_dir(), "owner checkout {owned:?} disappeared");
        assert!(
            registered(owned),
            "owner checkout {owned:?} lost its registration"
        );
    }
    assert_eq!(
        gateway.get("/api/sessions/current").json(200)["dirId"],
        "d1"
    );
    let sessions = gateway.state("sessions");
    let saved = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == "current")
        .unwrap();
    assert_eq!(saved["worktreePath"], json!(current));
    assert_eq!(
        saved["retiredWorktrees"][0]["worktreePath"],
        json!(retained)
    );
}

#[test]
fn cross_repo_task_relocation_requires_clean_worktree_and_uses_target_base_branch() {
    let mut gateway = Gateway::start("relocate-cross-repo");
    let source_repo = gateway.repo("source-repo");
    for idx in 1..=3 {
        fs::write(
            source_repo.join(format!("s{idx}.txt")),
            format!("src {idx}\n"),
        )
        .unwrap();
        gateway.git(&source_repo, &["add", "."]);
        gateway.git(
            &source_repo,
            &["commit", "-m", &format!("source commit {idx}")],
        );
    }
    let target_repo = gateway.repo("target-repo");
    let target_main = gateway.git(&target_repo, &["rev-parse", "refs/heads/main"]);

    let source_dir = gateway.register(&source_repo, "Source");
    let target_dir = gateway.register(&target_repo, "Target");
    let source_dir_id = source_dir["id"].as_str().unwrap().to_owned();
    let target_dir_id = target_dir["id"].as_str().unwrap().to_owned();

    let created = gateway
        .post(
            "/api/air/tasks",
            json!({
                "dirId": source_dir_id,
                "title": "Cross-repo relocate test",
                "clientMsgId": "relocate-test-1",
            }),
        )
        .json(200);
    let task_id = created["taskId"]
        .as_str()
        .or_else(|| created["task"]["id"].as_str())
        .unwrap_or_else(|| panic!("missing taskId in {created}"))
        .to_owned();
    let session_id = created["sessionId"]
        .as_str()
        .or_else(|| created["task"]["chatSessionId"].as_str())
        .unwrap_or_else(|| panic!("missing sessionId in {created}"))
        .to_owned();

    // Materialize a real worktree in source_repo and mark the session awake with
    // a stale hibernateSnapshot pointing to source_repo's HEAD.
    let source_wt = gateway.checkout(&source_repo, &session_id);
    let source_head = gateway.git(&source_wt, &["rev-parse", "HEAD"]);
    gateway.stop();
    let mut sessions = gateway.state("sessions");
    let row = sessions
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["id"] == session_id)
        .expect("task session record");
    row["worktreePath"] = json!(source_wt);
    row["branch"] = json!(format!("multicc/{session_id}"));
    row["workspaceState"] = json!("awake");
    row["workspaceBaseCommit"] = json!(source_head);
    row["hibernateSnapshot"] = json!(source_head);
    gateway.seed("sessions", &sessions);
    gateway.launch(false, false);

    // Uncommitted changes must block cross-directory relocation even if carry:true is sent.
    fs::write(source_wt.join("uncommitted.txt"), "wip\n").unwrap();
    let url = format!("/api/task-board/tasks/{task_id}/relocate");
    let dirty_refusal = gateway
        .post(&url, json!({"dirId": target_dir_id}))
        .json(409);
    assert_eq!(
        dirty_refusal,
        json!({"ok": false, "error": "WORKTREE_MIGRATION_SOURCE_DIRTY"})
    );
    let carry_refusal = gateway
        .post(&url, json!({"dirId": target_dir_id, "carry": true}))
        .json(409);
    assert_eq!(
        carry_refusal,
        json!({"ok": false, "error": "WORKTREE_MIGRATION_SOURCE_DIRTY"})
    );
    let expected_target_wt = target_repo.join(".multicc-worktrees").join(&session_id);
    assert!(!expected_target_wt.exists());

    // Once the user commits (or discards) the uncommitted changes, relocation succeeds
    // and builds the new worktree cleanly from target_repo's base branch (main),
    // without fetching source_repo's commits into target_repo.
    gateway.git(&source_wt, &["add", "uncommitted.txt"]);
    gateway.git(&source_wt, &["commit", "-m", "commit before move"]);
    let committed_source_head = gateway.git(&source_wt, &["rev-parse", "HEAD"]);

    let moved = gateway
        .post(&url, json!({"dirId": target_dir_id}))
        .json(200);
    assert_eq!(moved["ok"], true);
    assert_eq!(moved["dirId"], target_dir_id);
    assert_eq!(moved["carried"], Value::Null);
    assert!(expected_target_wt.is_dir());

    assert_eq!(
        gateway.git(&expected_target_wt, &["rev-parse", "HEAD"]),
        target_main
    );
    assert_eq!(
        gateway.git(&expected_target_wt, &["rev-list", "--count", "HEAD"]),
        "1"
    );
    assert_eq!(
        gateway.git(&expected_target_wt, &["rev-list", "--count", "main..HEAD"]),
        "0"
    );
    let cat_status = gateway
        .command("git")
        .current_dir(&target_repo)
        .args(["cat-file", "-t", &committed_source_head])
        .output()
        .unwrap()
        .status;
    assert!(
        !cat_status.success(),
        "source repo commit must never be fetched into unrelated target repo"
    );

    let saved = gateway
        .state("sessions")
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == session_id)
        .unwrap()
        .clone();
    assert_eq!(saved["dirId"], target_dir_id);
    assert_eq!(saved["workspaceBaseCommit"], target_main);
    assert_eq!(saved["hibernateSnapshot"], Value::Null);
}

#[test]
fn git_credentials_and_push_sync_recovery_work_across_hosts() {
    let gateway = Gateway::start("git-auth-sync");
    let repo = gateway.mkdir("work");
    gateway.git(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("file.txt"), "v1\n").unwrap();
    gateway.git(&repo, &["add", "file.txt"]);
    gateway.git(&repo, &["commit", "-m", "init"]);
    let dir = gateway.register(&repo, "Work");
    let id = dir["id"].as_str().unwrap();

    // 1. Multi-host credentials CRUD (GitHub + self-hosted GitLab + custom LAN Gitea)
    let initial = gateway.get("/api/git/credentials").json(200);
    assert_eq!(initial["ok"], true);
    assert_eq!(initial["credentials"].as_array().unwrap().len(), 0);
    assert!(initial["presets"].as_array().unwrap().len() >= 6);

    let saved_gl = gateway
        .post(
            "/api/git/credentials",
            json!({
                "originKey": "https://gitlab.corp.local:8443/team/app.git",
                "username": "",
                "token": "glpat-secret-xyz",
                "note": "Corp GitLab"
            }),
        )
        .json(200);
    assert_eq!(saved_gl["ok"], true);
    assert_eq!(
        saved_gl["credential"]["originKey"],
        "https://gitlab.corp.local:8443"
    );
    assert_eq!(saved_gl["credential"]["username"], "oauth2");
    assert_eq!(saved_gl["credential"]["supportsRepoCreate"], true);
    assert!(saved_gl["credential"].get("token").is_none());

    let saved_lan = gateway
        .post(
            "/api/git/credentials",
            json!({
                "originKey": "http://192.168.1.99:3000",
                "username": "alice",
                "token": "gitea-tok-123",
                "note": "LAN Gitea"
            }),
        )
        .json(200);
    assert_eq!(saved_lan["credential"]["provider"], "custom");
    assert_eq!(
        saved_lan["credential"]["originKey"],
        "http://192.168.1.99:3000"
    );

    // 2. Bind HTTPS remote via /remote and check /push-info picks up saved credential
    let set_remote = gateway
        .post(
            &format!("/api/directories/{id}/remote"),
            json!({"action": "set", "url": "https://gitlab.corp.local:8443/team/app.git"}),
        )
        .json(200);
    assert_eq!(set_remote["ok"], true);
    assert_eq!(set_remote["remote"]["provider"], "gitlab");
    assert_eq!(set_remote["remote"]["hasSavedCredential"], true);

    let push_info = gateway
        .get(&format!("/api/directories/{id}/push-info"))
        .json(200);
    assert_eq!(
        push_info["remote"]["originKey"],
        "https://gitlab.corp.local:8443"
    );
    assert_eq!(push_info["remote"]["hasSavedCredential"], true);
    assert_eq!(push_info["creatableHosts"].as_array().unwrap().len(), 1);

    // Delete credential and verify metadata updates
    let del = gateway
        .request(
            "DELETE",
            "/api/git/credentials?originKey=https%3A%2F%2Fgitlab.corp.local%3A8443",
            None,
        )
        .json(200);
    assert_eq!(del["removed"], true);
    let after_del = gateway
        .get(&format!("/api/directories/{id}/push-info"))
        .json(200);
    assert_eq!(after_del["remote"]["hasSavedCredential"], false);

    // 3. Real bare remote non-fast-forward -> git_remote_ahead -> /sync -> push succeeds
    let bare = gateway.mkdir("bare");
    gateway.git(&bare, &["init", "--bare", "-b", "main"]);
    gateway.git(&repo, &["remote", "set-url", "origin", path_text(&bare)]);
    gateway.git(&repo, &["push", "-u", "origin", "main"]);

    // Simulate another collaborator pushing a non-conflicting commit to bare
    let peer = gateway.mkdir("peer");
    gateway.git(&peer, &["clone", path_text(&bare), "."]);
    fs::write(peer.join("peer.txt"), "from peer\n").unwrap();
    gateway.git(&peer, &["add", "peer.txt"]);
    gateway.git(&peer, &["commit", "-m", "peer commit"]);
    gateway.git(&peer, &["push", "origin", "main"]);

    // Local commit on repo -> push must fail with structured code git_remote_ahead
    fs::write(repo.join("local.txt"), "from local\n").unwrap();
    gateway.git(&repo, &["add", "local.txt"]);
    gateway.git(&repo, &["commit", "-m", "local commit"]);

    let rejected = gateway
        .post(&format!("/api/directories/{id}/push"), json!({}))
        .json(400);
    assert_eq!(rejected["ok"], false);
    assert_eq!(rejected["code"], "git_remote_ahead");

    // /sync fetches + rebases cleanly, then /push succeeds
    let synced = gateway
        .post(&format!("/api/directories/{id}/sync"), json!({}))
        .json(200);
    assert_eq!(synced["ok"], true);
    assert_eq!(synced["synced"], true);

    let pushed = gateway
        .post(&format!("/api/directories/{id}/push"), json!({}))
        .json(200);
    assert_eq!(pushed["ok"], true);
    assert_eq!(pushed["pushed"], true);
    assert!(repo.join("peer.txt").exists());
    assert!(repo.join("local.txt").exists());
}

#[test]
fn broken_project_directory_surfaces_actionable_workspace_errors_instead_of_air_request_failed() {
    let mut gateway = Gateway::start("broken-workspace-errors");
    let repo = gateway.mkdir("cockpit-repo");
    gateway.git(&repo, &["init", "-b", "sprint/default"]);
    fs::write(repo.join("README.md"), "cockpit\n").unwrap();
    gateway.git(&repo, &["add", "README.md"]);
    gateway.git(&repo, &["commit", "-m", "init"]);

    let other_repo = gateway.repo("other-repo");
    let dir = gateway.register(&repo, "驾驶舱项目");
    let other_dir = gateway.register(&other_repo, "新项目");
    let dir_id = dir["id"].as_str().unwrap().to_owned();
    let other_dir_id = other_dir["id"].as_str().unwrap().to_owned();

    let created = gateway
        .post(
            "/api/air/tasks",
            json!({
                "dirId": dir_id,
                "title": "恢复工作区报错测试",
                "clientMsgId": "broken-ws-create-1",
            }),
        )
        .json(200);
    let task_id = created["taskId"].as_str().unwrap().to_owned();
    let session_id = created["sessionId"].as_str().unwrap().to_owned();
    let shell_id = created["shellId"].as_str().unwrap().to_owned();

    // Seed the session as hibernated so sending a message exercises `air_workspace::restore`.
    let wt_path = repo.join(".multicc-worktrees").join(&session_id);
    gateway.stop();
    let mut sessions = gateway.state("sessions");
    let row = sessions
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["id"] == session_id)
        .expect("task session record");
    row["worktreePath"] = json!(wt_path);
    row["branch"] = json!(format!("multicc/{session_id}"));
    row["workspaceState"] = json!("hibernated");
    gateway.seed("sessions", &sessions);
    gateway.launch(false, false);

    // 1. Exact incident: repo re-initialized on `main` so configured `sprint/default` is missing.
    fs::remove_dir_all(repo.join(".git")).unwrap();
    gateway.git(&repo, &["init", "-b", "main"]);
    gateway.git(
        &repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "chore: initialize repository",
        ],
    );
    let missing_branch = gateway
        .post(
            &format!("/api/task-shells/{shell_id}/messages"),
            json!({
                "text": "hello",
                "clientMsgId": "broken-ws-msg-1",
            }),
        )
        .json(409);
    assert_eq!(missing_branch["code"], "workspace_base_branch_missing");
    let msg1 = missing_branch["message"].as_str().unwrap_or("");
    assert!(
        msg1.contains("驾驶舱项目"),
        "expected project name in {msg1}"
    );
    assert!(
        msg1.contains("sprint/default"),
        "expected base branch in {msg1}"
    );
    assert!(
        !msg1.contains("air_request_failed"),
        "must not leak opaque code: {msg1}"
    );

    // 2. `.git` deleted from an already-initialized directory: must report missing git repo
    // and must NOT silently recreate `.git` with an empty commit.
    fs::remove_dir_all(repo.join(".git")).unwrap();
    let missing_git = gateway
        .post(
            &format!("/api/task-shells/{shell_id}/messages"),
            json!({
                "text": "hello",
                "clientMsgId": "broken-ws-msg-2",
            }),
        )
        .json(409);
    assert_eq!(missing_git["code"], "workspace_git_repo_missing");
    let msg2 = missing_git["message"].as_str().unwrap_or("");
    assert!(
        msg2.contains("驾驶舱项目"),
        "expected project name in {msg2}"
    );
    assert!(
        msg2.contains("Git 仓库已丢失"),
        "expected git repo guidance in {msg2}"
    );
    assert!(
        !repo.join(".git").exists(),
        "must not silently run `git init` when an initialized project's .git vanished"
    );

    // 3. Entire project directory deleted from disk: both message delivery and task relocation
    // must report `workspace_directory_path_missing` with a clear message instead of 500 `air_request_failed`.
    fs::remove_dir_all(&repo).unwrap();
    let missing_dir = gateway
        .post(
            &format!("/api/task-shells/{shell_id}/messages"),
            json!({
                "text": "hello",
                "clientMsgId": "broken-ws-msg-3",
            }),
        )
        .json(409);
    assert_eq!(missing_dir["code"], "workspace_directory_path_missing");
    let msg3 = missing_dir["message"].as_str().unwrap_or("");
    assert!(
        msg3.contains("驾驶舱项目"),
        "expected project name in {msg3}"
    );
    assert!(
        msg3.contains("不存在"),
        "expected missing-dir explanation in {msg3}"
    );

    let relocate_err = gateway
        .post(
            &format!("/api/task-board/tasks/{task_id}/relocate"),
            json!({ "dirId": other_dir_id }),
        )
        .json(409);
    assert_eq!(relocate_err["ok"], false);
    assert_eq!(relocate_err["error"], "workspace_directory_path_missing");
    assert!(
        relocate_err["message"]
            .as_str()
            .is_some_and(|text| text.contains("驾驶舱项目") && text.contains("不存在")),
        "expected friendly relocation error message: {relocate_err}"
    );
}

fn join_chat(gateway: &Gateway, dir_id: &str, label: &str) -> String {
    gateway
        .post(
            &format!("/api/directories/{dir_id}/sessions"),
            json!({"kind":"terminal","cli":"claude","label":label}),
        )
        .json(200)["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn listed(gateway: &Gateway, name: &str, dir_id: &str) -> usize {
    gateway
        .state(name)
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["id"] == dir_id || row["dirId"] == dir_id)
        .count()
}

#[test]
fn project_folder_deleted_on_disk_can_still_be_removed_from_multicc() {
    let gateway = Gateway::start("folder-deleted-on-disk");
    let repo = gateway.repo("cockpit");
    let dir = gateway.register(&repo, "驾驶舱项目");
    let dir_id = dir["id"].as_str().unwrap().to_owned();
    let url = format!("/api/directories/{dir_id}");
    let task = gateway
        .post(
            "/api/air/tasks",
            json!({"dirId":dir_id,"title":"目录被删后的清理","clientMsgId":"folder-deleted-create-1"}),
        )
        .json(200);
    let task_id = task["taskId"].as_str().unwrap().to_owned();
    let task_session = task["sessionId"].as_str().unwrap().to_owned();
    gateway.checkout(&repo, &task_session);
    let chat = join_chat(&gateway, &dir_id, "本地会话");
    let untracked = repo.join(WORKTREES).join(&chat).join("untracked.txt");
    fs::write(&untracked, "lost with the folder\n").unwrap();

    // The user deletes the project folder in Finder.
    fs::remove_dir_all(&repo).unwrap();

    let removed = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(200);
    assert_eq!(
        removed,
        json!({"ok":true,"removedSessions":2}),
        "{}",
        gateway.log()
    );
    assert!(
        !repo.exists(),
        "removing the record must not touch the disk"
    );
    assert_eq!(listed(&gateway, "directories", &dir_id), 0);
    assert_eq!(listed(&gateway, "sessions", &dir_id), 0);
    assert!(gateway
        .get("/api/directories")
        .json(200)
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["id"] != dir_id));
    gateway.get(&format!("/api/sessions/{chat}")).json(404);
    gateway
        .get(&format!("/api/sessions/{task_session}"))
        .json(404);
    eprintln!(
        "TASK-BOARD-AFTER-CASCADE {}",
        gateway.state("task_board")["tasks"][&task_id]
    );
}

#[test]
fn session_in_a_project_folder_deleted_on_disk_can_still_be_deleted() {
    let gateway = Gateway::start("folder-deleted-session");
    let repo = gateway.repo("cockpit");
    let dir = gateway.register(&repo, "驾驶舱项目");
    let dir_id = dir["id"].as_str().unwrap().to_owned();
    let chat = join_chat(&gateway, &dir_id, "休眠会话");
    let untracked = repo.join(WORKTREES).join(&chat).join("untracked.txt");
    fs::write(&untracked, "lost with the folder\n").unwrap();

    // Before the folder goes, the uncommitted file keeps the session (no force).
    let dirty = gateway
        .request("DELETE", &format!("/api/sessions/{chat}"), None)
        .json(409);
    assert_eq!(dirty["reasons"], json!(["dirty"]));
    fs::remove_dir_all(&repo).unwrap();

    // The file went with the folder, so there is nothing left to protect.
    let deleted = gateway
        .request("DELETE", &format!("/api/sessions/{chat}"), None)
        .json(200);
    assert_eq!(deleted, json!({"ok":true,"forced":false,"backup":null}));
    gateway.get(&format!("/api/sessions/{chat}")).json(404);
    // The project itself stays until the user removes it.
    assert_eq!(gateway.directory(&dir_id)["name"], "驾驶舱项目");
}

#[test]
fn task_in_a_project_folder_deleted_on_disk_can_still_be_deleted() {
    let (gateway, repo, task, session) = task_checkout("task-folder-deleted");
    let url = format!("/api/task-board/tasks/{task}");
    let wt = repo.join(WORKTREES).join(&session);
    fs::write(wt.join("untracked.txt"), "lost with the folder\n").unwrap();
    let dirty = gateway.request("DELETE", &url, None).json(409);
    assert_eq!(dirty["error"], "task_workspace_dirty");

    fs::remove_dir_all(&repo).unwrap();
    let deleted = gateway.request("DELETE", &url, None).json(200);
    assert_eq!(deleted["deleted"], true, "{deleted}");
    assert_eq!(deleted["taskIds"], json!([task]));
    gateway.get(&format!("/api/sessions/{session}")).json(404);
    assert!(gateway.state("task_board")["tasks"][&task].is_null());
}

#[test]
fn pending_cleanup_of_a_folder_deleted_on_disk_no_longer_wedges_the_project() {
    let gateway = Gateway::start("pending-cleanup-folder-deleted");
    let repo = gateway.repo("cockpit");
    let dir = gateway.register(&repo, "驾驶舱项目");
    let dir_id = dir["id"].as_str().unwrap().to_owned();
    let url = format!("/api/directories/{dir_id}");
    let chat = join_chat(&gateway, &dir_id, "cleanup fails first");
    fs::write(
        repo.join(WORKTREES).join(&chat).join("untracked.txt"),
        "keep this after retry\n",
    )
    .unwrap();
    // A file at the backup parent makes directory creation fail regardless of
    // the test user's permissions, so the Git cleanup stays pending.
    fs::write(repo.join(".git/multicc-backups"), "block backups").unwrap();
    let pending = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(400);
    assert_eq!(pending["code"], "session_cleanup_pending");
    assert_eq!(pending["sessionRemoved"], true);

    // The user then deletes the folder, so the pending Git cleanup can never run.
    fs::remove_dir_all(&repo).unwrap();
    let removed = gateway
        .request("DELETE", &format!("{url}?force=1"), None)
        .json(200);
    assert_eq!(removed, json!({"ok":true,"removedSessions":0}));
    assert_eq!(listed(&gateway, "directories", &dir_id), 0);
}
