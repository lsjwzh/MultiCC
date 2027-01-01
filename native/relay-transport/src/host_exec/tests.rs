// Tests for `host_exec` live in this child module so the parent file
// stays within the repository line budget (scripts/check-source-line-budget.js).

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn output_redaction_precedes_truncation_at_secret_boundary() {
    let secret = "secret-crosses-output-limit";
    let input = format!("{}{secret}", "x".repeat(MAX_OUTPUT_BYTES - 4));
    let secrets = normalize_secrets([JsString::from_rust_str(secret)]);
    let output = redact_output(input.as_bytes(), &secrets);
    assert!(!output.contains("secr"));
}

#[cfg(unix)]
#[tokio::test]
async fn host_exec_secrets_apply_policy_preserve_overrides_and_redact_output() {
    let token = generate_token().unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: std::env::temp_dir(),
        remote_root: "/remote".into(),
        file_mode: "remote_mcp".into(),
        token: token.clone(),
        data_root: None,
        before_exec: None,
        after_exec: None,
        router: Some(HostExecRouter {
            base_url: "http://127.0.0.1:12345".into(),
            capability: "temporary-router-secret".into(),
        }),
        secrets: Some(Arc::new(|| {
            Box::pin(async {
                Ok(HostExecSecrets {
                    allowed: vec![
                        ("MULTICC_TEST_VAULT".into(), "excluded-value".into()),
                        ("INJECT_TEST_KEY".into(), "secret+value/123".into()),
                        ("OVERRIDE_TEST_KEY".into(), "vault-value-123".into()),
                        ("bad-name".into(), "invalid-value".into()),
                    ],
                    denied: vec!["DENIED_TEST_KEY".into(), "HOME".into()],
                })
            })
        })),
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response: Value = client.post(format!("http://{addr}/exec"))
            .bearer_auth(&token)
            .json(&json!({
                "command": "test \"$INJECT_TEST_KEY\" = 'secret+value/123' && test \"$OVERRIDE_TEST_KEY\" = 'override-value-123' && test -z \"$DENIED_TEST_KEY\" && test -z \"$HOME\" && test -z \"$MULTICC_TEST_VAULT\" && test \"$MULTICC_BASE_URL\" = 'http://127.0.0.1:12345' && test \"$MULTICC_ROUTER_CAPABILITY\" = 'temporary-router-secret' && printf '%s' \"$MULTICC_ROUTER_CAPABILITY\" && printf '%s %s' \"$INJECT_TEST_KEY\" 'c2VjcmV0K3ZhbHVlLzEyMw==' && printf '%s' \"$OVERRIDE_TEST_KEY\" >&2",
                "env": {"DENIED_TEST_KEY":"remote-value", "OVERRIDE_TEST_KEY":"override-value-123"}
            })).send().await.unwrap().json().await.unwrap();
    assert_eq!(response["exitCode"], 0, "{response}");
    let stdout = response["stdout"].as_str().unwrap();
    let stderr = response["stderr"].as_str().unwrap();
    assert!(!stdout.contains("temporary-router-secret"));
    assert!(!stdout.contains("secret+value/123"));
    assert!(!stdout.contains("c2VjcmV0K3ZhbHVlLzEyMw=="));
    assert!(!stderr.contains("override-value-123"));
    handle.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn host_exec_secrets_failure_refuses_to_run_command() {
    let token = generate_token().unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: std::env::temp_dir(),
        remote_root: "/remote".into(),
        file_mode: "remote_mcp".into(),
        token: token.clone(),
        data_root: None,
        before_exec: None,
        after_exec: None,
        secrets: Some(Arc::new(|| Box::pin(async { Err("audit failed".into()) }))),
        router: None,
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let response = client
        .post(format!("http://{addr}/exec"))
        .bearer_auth(token)
        .json(&json!({"command":"exit 0"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = response.text().await.unwrap();
    assert!(!body.contains("audit failed"));
    handle.abort();
}

#[tokio::test]
async fn host_exec_server_runs_commands_fs_ops_and_enforces_auth_and_jail() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-host-exec-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("sub")).unwrap();

    let before_count = Arc::new(AtomicUsize::new(0));
    let after_count = Arc::new(AtomicUsize::new(0));
    let b = before_count.clone();
    let a = after_count.clone();
    let token = generate_token().unwrap();

    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: dir.clone(),
        remote_root: "/remote/ws/demo".to_string(),
        file_mode: "remote_mcp".to_string(),
        token: token.clone(),
        data_root: None,
        before_exec: Some(Arc::new(move || {
            let b = b.clone();
            Box::pin(async move {
                b.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })),
        after_exec: Some(Arc::new(move || {
            let a = a.clone();
            Box::pin(async move {
                a.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        })),
        secrets: None,
        router: None,
    })
    .await
    .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");
    let post_raw = |url: String, auth: Option<&str>, body: Value| {
        let mut req = client
            .post(url)
            .header("Content-Type", "application/json")
            .body(serde_json::to_vec(&body).unwrap());
        if let Some(a) = auth {
            req = req.header("Authorization", a);
        }
        req.send()
    };

    // Unauthorized request must get 401
    let unauth = post_raw(
        format!("{base}/exec"),
        None,
        json!({ "command": "echo nope" }),
    )
    .await
    .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    // Authorized fs/write + fs/read + fs/list
    let auth = format!("Bearer {token}");
    let w: Value = serde_json::from_slice(
        &post_raw(
            format!("{base}/fs/write"),
            Some(&auth),
            json!({ "path": "sub/hello.txt", "content": "hello host" }),
        )
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(w["ok"], true);

    let r: Value = serde_json::from_slice(
        &post_raw(
            format!("{base}/fs/read"),
            Some(&auth),
            json!({ "path": "/remote/ws/demo/sub/hello.txt" }),
        )
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(r["ok"], true);
    assert_eq!(r["content"], "hello host");

    // Authorized fs/edit replaces exact text in-place
    let e: Value = serde_json::from_slice(
        &post_raw(
            format!("{base}/fs/edit"),
            Some(&auth),
            json!({
                "path": "/remote/ws/demo/sub/hello.txt",
                "oldText": "host",
                "newText": "edited-host",
            }),
        )
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(e["ok"], true);
    assert_eq!(e["replacements"], 1);
    assert_eq!(
        std::fs::read_to_string(dir.join("sub/hello.txt")).unwrap(),
        "hello edited-host"
    );
    // Restore original content before subsequent cat assertion
    let _ = post_raw(
        format!("{base}/fs/edit"),
        Some(&auth),
        json!({
            "path": "sub/hello.txt",
            "oldText": "edited-host",
            "newText": "host",
        }),
    )
    .await
    .unwrap();

    // Escape attempt must be 403
    let esc = post_raw(
        format!("{base}/fs/read"),
        Some(&auth),
        json!({ "path": "../../etc/passwd" }),
    )
    .await
    .unwrap();
    assert_eq!(esc.status(), StatusCode::FORBIDDEN);

    // Authorized /exec maps remote cwd to local dir and runs before/after hooks
    let exec: Value = serde_json::from_slice(
        &post_raw(
            format!("{base}/exec"),
            Some(&auth),
            json!({
                "command": "cat hello.txt",
                "cwd": "/remote/ws/demo/sub"
            }),
        )
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(exec["ok"], true);
    assert_eq!(exec["exitCode"], 0);
    assert!(exec.get("status").is_none());
    assert!(exec.get("jobId").is_none());
    let jobs_dir = jobs::jobs_base_dir(&dir, &token).unwrap();
    assert!(!std::fs::read_dir(jobs_dir)
        .unwrap()
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with("job-")));
    assert_eq!(exec["stdout"].as_str().unwrap().trim(), "hello host");
    assert_eq!(before_count.load(Ordering::SeqCst), 1);
    assert_eq!(after_count.load(Ordering::SeqCst), 1);

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn host_exec_allows_readonly_skill_dirs_and_view_image_while_blocking_writes() {
    let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
    let base_dir = std::env::temp_dir().join(format!(
        "multicc-host-exec-ro-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let ws = base_dir.join("ws");
    let ro_skills = base_dir.join("skills-ro");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(ro_skills.join("my-skill")).unwrap();
    std::fs::write(
        ro_skills.join("my-skill").join("SKILL.md"),
        "---\nname: my-skill\n---\n# Hello Skill\n",
    )
    .unwrap();
    let img_bytes: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    std::fs::write(ws.join("screen.png"), img_bytes).unwrap();

    std::env::set_var("MULTICC_HOST_EXEC_READONLY_DIRS", &ro_skills);
    let token = generate_token().unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: ws.clone(),
        remote_root: ws.to_string_lossy().into_owned(),
        file_mode: "remote_mcp".to_string(),
        token: token.clone(),
        data_root: None,
        before_exec: None,
        after_exec: None,
        secrets: None,
        router: None,
    })
    .await
    .unwrap();
    std::env::remove_var("MULTICC_HOST_EXEC_READONLY_DIRS");

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://127.0.0.1:{}", addr.port());
    let auth = format!("Bearer {token}");
    let skill_md = ro_skills.join("my-skill").join("SKILL.md");
    let post_val = |url: String, body: Value| {
        let c = client.clone();
        let a = auth.clone();
        async move {
            c.post(url)
                .header("Authorization", a)
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap()
        }
    };

    // 1. Reading SKILL.md inside readonly skill root succeeds
    let read_resp = post_val(
        format!("{base}/fs/read"),
        json!({ "path": skill_md.to_string_lossy() }),
    )
    .await;
    assert_eq!(read_resp.status(), StatusCode::OK);
    let read_json: Value = serde_json::from_slice(&read_resp.bytes().await.unwrap()).unwrap();
    assert_eq!(read_json["ok"], true);
    assert!(read_json["content"]
        .as_str()
        .unwrap()
        .contains("Hello Skill"));

    // 2. Writing into readonly skill root MUST be forbidden (403)!
    let write_resp = post_val(
        format!("{base}/fs/write"),
        json!({ "path": skill_md.to_string_lossy(), "content": "hacked" }),
    )
    .await;
    assert_eq!(write_resp.status(), StatusCode::FORBIDDEN);

    // 3. /fs/view_image returns base64 + mediaType
    let img_resp = post_val(
        format!("{base}/fs/view_image"),
        json!({ "path": "screen.png" }),
    )
    .await;
    assert_eq!(img_resp.status(), StatusCode::OK);
    let img_json: Value = serde_json::from_slice(&img_resp.bytes().await.unwrap()).unwrap();
    assert_eq!(img_json["ok"], true);
    assert_eq!(img_json["mediaType"], "image/png");
    assert_eq!(img_json["bytes"], img_bytes.len() as u64);
    assert!(!img_json["dataBase64"].as_str().unwrap().is_empty());

    handle.abort();
    let _ = std::fs::remove_dir_all(&base_dir);
}

#[test]
#[cfg(unix)]
fn temp_entry_ownership_only_accepts_entries_we_created() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-host-exec-owner-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let mine = dir.join("multicc_shot.png");
    std::fs::write(&mine, b"x").unwrap();

    assert!(temp_entry_owned_by_current_user(&mine));
    // 不存在的路径不能因为前缀而放行。
    assert!(!temp_entry_owned_by_current_user(
        &dir.join("multicc_missing.png")
    ));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn host_exec_allows_managed_roots_and_main_repo_while_guarding_sibling_worktrees() {
    let _guard = crate::egress_runtime::TEST_ENV_LOCK.lock().await;
    let base_dir = std::env::temp_dir().join(format!(
        "multicc-host-exec-managed-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let main_repo = base_dir.join("main-repo");
    let own_wt = main_repo.join(".multicc-worktrees").join("task-own");
    let sibling_wt = main_repo.join(".multicc-worktrees").join("task-sibling");
    let other_project = base_dir.join("other-project");
    let other_wt = other_project.join(".multicc-worktrees").join("task-other");
    let outside_dir = base_dir.join("outside-unmanaged");
    let data_root = base_dir.join("data-root");

    std::fs::create_dir_all(main_repo.join(".git").join("worktrees").join("task-own")).unwrap();
    std::fs::create_dir_all(main_repo.join("config")).unwrap();
    std::fs::create_dir_all(&own_wt).unwrap();
    std::fs::create_dir_all(&sibling_wt).unwrap();
    std::fs::create_dir_all(&other_project).unwrap();
    std::fs::create_dir_all(&other_wt).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::create_dir_all(&data_root).unwrap();

    // Standard git worktree metadata pointing to main_repo/.git
    std::fs::write(
        main_repo
            .join(".git")
            .join("worktrees")
            .join("task-own")
            .join("commondir"),
        "../..\n",
    )
    .unwrap();
    std::fs::write(
        own_wt.join(".git"),
        format!(
            "gitdir: {}\n",
            main_repo
                .join(".git")
                .join("worktrees")
                .join("task-own")
                .display()
        ),
    )
    .unwrap();

    std::fs::write(main_repo.join("config").join("shared.env"), "FOO=bar\n").unwrap();
    std::fs::write(sibling_wt.join("note.txt"), "sibling-secret\n").unwrap();
    std::fs::write(other_project.join("README.md"), "other-project-doc\n").unwrap();
    std::fs::write(other_wt.join("wip.txt"), "other-wt-wip\n").unwrap();
    std::fs::write(outside_dir.join("private.txt"), "do-not-touch\n").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            main_repo.join("config").join("shared.env"),
            own_wt.join("linked-shared.env"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            sibling_wt.join("note.txt"),
            own_wt.join("linked-sibling.txt"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            outside_dir.join("new-outside.txt"),
            own_wt.join("dangling-outside.txt"),
        )
        .unwrap();
    }

    // Register other_project + unsafe "/" and HOME (both unsafe ones must be ignored!)
    let home_str = client_home_dir()
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    std::fs::write(
        data_root.join("directories.json"),
        json!([
            { "id": "d-other", "name": "other", "path": other_project.to_string_lossy() },
            { "id": "d-root", "name": "root", "path": "/" },
            { "id": "d-home", "name": "home", "path": home_str }
        ])
        .to_string(),
    )
    .unwrap();

    let token = generate_token().unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: own_wt.clone(),
        remote_root: "/remote/ws/task-own".to_string(),
        file_mode: "remote_mcp".to_string(),
        token: token.clone(),
        data_root: Some(data_root.clone()),
        before_exec: None,
        after_exec: None,
        secrets: None,
        router: None,
    })
    .await
    .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");
    let auth = format!("Bearer {token}");
    let post_val = |url: String, body: Value| {
        let c = client.clone();
        let a = auth.clone();
        async move {
            c.post(url)
                .header("Authorization", a)
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap()
        }
    };

    // 0. /info exposes canonical managedRoots (main_repo + other_project, never / or HOME)
    let info: Value = client
        .get(format!("{base}/info"))
        .header("Authorization", &auth)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let managed = info["managedRoots"].as_array().unwrap();
    let canon_main = std::fs::canonicalize(&main_repo)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let canon_other = std::fs::canonicalize(&other_project)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(managed
        .iter()
        .any(|v| v.as_str() == Some(canon_main.as_str())));
    assert!(managed
        .iter()
        .any(|v| v.as_str() == Some(canon_other.as_str())));
    assert!(!managed.iter().any(|v| v.as_str() == Some("/")));

    // 1. Main repo: exec cwd + read + write + edit all succeed
    let exec_main: Value = post_val(
        format!("{base}/exec"),
        json!({ "command": "cat config/shared.env", "cwd": main_repo.to_string_lossy() }),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(exec_main["exitCode"], 0, "{exec_main}");
    assert_eq!(exec_main["stdout"].as_str().unwrap().trim(), "FOO=bar");

    let read_main: Value = post_val(
        format!("{base}/fs/read"),
        json!({ "path": main_repo.join("config/shared.env").to_string_lossy() }),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(read_main["ok"], true);
    assert_eq!(read_main["content"], "FOO=bar\n");

    let write_main = post_val(
        format!("{base}/fs/write"),
        json!({ "path": main_repo.join("config/new.env").to_string_lossy(), "content": "A=1\n" }),
    )
    .await;
    assert_eq!(write_main.status(), StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(main_repo.join("config/new.env")).unwrap(),
        "A=1\n"
    );

    let edit_main = post_val(
        format!("{base}/fs/edit"),
        json!({
            "path": main_repo.join("config/new.env").to_string_lossy(),
            "oldText": "A=1",
            "newText": "A=2"
        }),
    )
    .await;
    assert_eq!(edit_main.status(), StatusCode::OK);
    assert_eq!(
        std::fs::read_to_string(main_repo.join("config/new.env")).unwrap(),
        "A=2\n"
    );

    // 2. Other MultiCC-managed project from directories.json: read + write + exec cwd succeed
    let read_other: Value = post_val(
        format!("{base}/fs/read"),
        json!({ "path": other_project.join("README.md").to_string_lossy() }),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(read_other["ok"], true);
    assert_eq!(read_other["content"], "other-project-doc\n");

    let write_other = post_val(
        format!("{base}/fs/write"),
        json!({ "path": other_project.join("created.txt").to_string_lossy(), "content": "ok" }),
    )
    .await;
    assert_eq!(write_other.status(), StatusCode::OK);

    let exec_other: Value = post_val(
        format!("{base}/exec"),
        json!({ "command": "cat README.md", "cwd": other_project.to_string_lossy() }),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(exec_other["exitCode"], 0, "{exec_other}");

    // 3. Sibling worktrees: read & exec cwd allowed, write & edit FORBIDDEN (both direct & via symlink)
    let read_sibling = post_val(
        format!("{base}/fs/read"),
        json!({ "path": sibling_wt.join("note.txt").to_string_lossy() }),
    )
    .await;
    assert_eq!(read_sibling.status(), StatusCode::OK);

    let exec_sibling = post_val(
        format!("{base}/exec"),
        json!({ "command": "cat note.txt", "cwd": sibling_wt.to_string_lossy() }),
    )
    .await;
    assert_eq!(exec_sibling.status(), StatusCode::OK);

    let write_sibling = post_val(
        format!("{base}/fs/write"),
        json!({ "path": sibling_wt.join("note.txt").to_string_lossy(), "content": "clobber" }),
    )
    .await;
    assert_eq!(write_sibling.status(), StatusCode::FORBIDDEN);

    let edit_sibling = post_val(
        format!("{base}/fs/edit"),
        json!({
            "path": sibling_wt.join("note.txt").to_string_lossy(),
            "oldText": "sibling",
            "newText": "hacked"
        }),
    )
    .await;
    assert_eq!(edit_sibling.status(), StatusCode::FORBIDDEN);

    let write_other_wt = post_val(
        format!("{base}/fs/write"),
        json!({ "path": other_wt.join("wip.txt").to_string_lossy(), "content": "clobber" }),
    )
    .await;
    assert_eq!(write_other_wt.status(), StatusCode::FORBIDDEN);

    #[cfg(unix)]
    {
        // Symlink inside own worktree -> main repo shared file: read & edit allowed
        let read_link = post_val(
            format!("{base}/fs/read"),
            json!({ "path": "linked-shared.env" }),
        )
        .await;
        assert_eq!(read_link.status(), StatusCode::OK);

        // Symlink inside own worktree -> sibling worktree: write FORBIDDEN
        let write_sibling_link = post_val(
            format!("{base}/fs/write"),
            json!({ "path": "linked-sibling.txt", "content": "clobber" }),
        )
        .await;
        assert_eq!(write_sibling_link.status(), StatusCode::FORBIDDEN);

        // Dangling symlink inside own worktree -> outside unmanaged dir: write FORBIDDEN
        let write_dangling = post_val(
            format!("{base}/fs/write"),
            json!({ "path": "dangling-outside.txt", "content": "escape" }),
        )
        .await;
        assert_eq!(write_dangling.status(), StatusCode::FORBIDDEN);
        assert!(!outside_dir.join("new-outside.txt").exists());
    }

    // 4. Outside unmanaged directory: read, write, edit, exec cwd all FORBIDDEN
    assert_eq!(
        post_val(
            format!("{base}/fs/read"),
            json!({ "path": outside_dir.join("private.txt").to_string_lossy() }),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_val(
            format!("{base}/fs/write"),
            json!({ "path": outside_dir.join("private.txt").to_string_lossy(), "content": "x" }),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post_val(
            format!("{base}/exec"),
            json!({ "command": "pwd", "cwd": outside_dir.to_string_lossy() }),
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );

    handle.abort();
    let _ = std::fs::remove_dir_all(&base_dir);
}

#[cfg(unix)]
#[tokio::test]
async fn host_exec_background_job_lifecycle_detach_and_kill() {
    let dir = std::env::temp_dir().join(format!(
        "multicc-host-exec-bg-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let token = generate_token().unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: dir.clone(),
        remote_root: "/remote/ws/demo".to_string(),
        file_mode: "remote_mcp".to_string(),
        token: token.clone(),
        data_root: None,
        before_exec: None,
        after_exec: None,
        secrets: None,
        router: None,
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let base = format!("http://{addr}");
    let auth = format!("Bearer {token}");
    let post_val = |url: String, body: Value| {
        let c = client.clone();
        let a = auth.clone();
        async move {
            c.post(url)
                .header("Authorization", a)
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(&body).unwrap())
                .send()
                .await
                .unwrap()
        }
    };

    let timed: Value = post_val(
        format!("{base}/exec"),
        json!({"command":"exec sleep 5", "timeoutMs":1000}),
    )
    .await
    .json()
    .await
    .unwrap();
    assert_eq!(timed["timedOut"], true, "{timed}");
    assert!(timed.get("jobId").is_none());

    // 显式后台：立即返回 running + jobId，轮询等到完成并拿到输出尾。
    let started: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/exec"),
            json!({ "command": "sleep 0.4; echo bg-done", "background": true }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(started["ok"], true);
    assert_eq!(started["status"], "running");
    let job_id = started["jobId"].as_str().unwrap().to_string();
    assert!(job_id.starts_with("job-"));

    let polled: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/jobs/poll"),
            json!({ "jobId": job_id, "waitMs": 5000 }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(polled["status"], "done");
    assert_eq!(polled["exitCode"], 0);
    assert!(polled["stdoutTail"].as_str().unwrap().contains("bg-done"));

    // detach_after 窗口：先返回 running，之后轮询完成。
    let detached: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/exec"),
            json!({ "command": "sleep 0.4; echo detach-done", "detachAfterMs": 50 }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(detached["status"], "running");
    let detach_job = detached["jobId"].as_str().unwrap().to_string();
    let polled2: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/jobs/poll"),
            json!({ "jobId": detach_job, "waitMs": 5000 }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(polled2["status"], "done");
    assert!(polled2["stdoutTail"]
        .as_str()
        .unwrap()
        .contains("detach-done"));

    // 终止长睡作业：进程组收到 TERM 后轮询见 done。
    let sleeper: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/exec"),
            json!({ "command": "sleep 30", "background": true }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    let sleep_job = sleeper["jobId"].as_str().unwrap().to_string();
    let killed: Value = serde_json::from_slice(
        &post_val(format!("{base}/jobs/kill"), json!({ "jobId": sleep_job }))
            .await
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(killed["ok"], true);
    let polled3: Value = serde_json::from_slice(
        &post_val(
            format!("{base}/jobs/poll"),
            json!({ "jobId": sleep_job, "waitMs": 5000 }),
        )
        .await
        .bytes()
        .await
        .unwrap(),
    )
    .unwrap();
    assert_eq!(polled3["status"], "done");

    // 列表能看到刚跑过的作业。
    let list: Value = serde_json::from_slice(
        &post_val(format!("{base}/jobs/list"), json!({}))
            .await
            .bytes()
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(list["ok"], true);
    let ids: Vec<&str> = list["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|job| job["jobId"].as_str())
        .collect();
    assert!(ids.contains(&job_id.as_str()));

    handle.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn host_exec_background_logs_are_redacted_across_turns_and_scoped_to_session() {
    let root = std::env::temp_dir().join(generate_token().unwrap());
    std::fs::create_dir(&root).unwrap();
    let start = |session: &str, token: &str| {
        start_host_exec_server_with_router(
            HostExecServerConfig {
                local_root: root.clone(),
                remote_root: "/remote".into(),
                file_mode: "remote_mcp".into(),
                token: token.into(),
                data_root: None,
                before_exec: None,
                after_exec: None,
                secrets: None,
                router: Some(HostExecRouter {
                    base_url: "http://127.0.0.1:12345".into(),
                    capability: "temporary-local-secret".into(),
                }),
            },
            Some(LocalRouterConfig {
                base_url: "http://127.0.0.1:12345".into(),
                capability: "never-in-child".into(),
                session_id: session.into(),
                turn_id: token.into(),
                origin_dispatch_id: String::new(),
                approved_question_id: String::new(),
                image_bridge: String::new(),
            }),
        )
    };
    let (addr, handle) = start("one", "first").await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let started = client.post(format!("http://{addr}/exec")).bearer_auth("first")
            .json(&json!({"background":true,"command":r#"sleep 0.1; printf '%s' "$MULTICC_ROUTER_CAPABILITY"; echo finished; echo "$MULTICC_ROUTER_CAPABILITY" >&2"#}))
            .send().await.unwrap().json::<Value>().await.unwrap();
    assert_eq!(started["status"], "running");
    handle.abort();
    let poll = |addr: SocketAddr, token: &str| {
        client
            .post(format!("http://{addr}/jobs/poll"))
            .bearer_auth(token)
            .json(&json!({"jobId":started["jobId"],"waitMs":5000}))
            .send()
    };
    let (addr, handle) = start("two", "second").await.unwrap();
    assert_eq!(
        poll(addr, "second").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    handle.abort();
    let (addr, handle) = start("one", "third").await.unwrap();
    let result = poll(addr, "third")
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["status"], "done", "{result}");
    assert!(result["stdoutTail"].as_str().unwrap().contains("finished"));
    assert!(!result.to_string().contains("temporary-local-secret"));
    assert!(!result.to_string().contains("never-in-child"));
    handle.abort();
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[tokio::test]
async fn host_exec_out_of_jail_requires_matching_user_confirmation() {
    let dir = std::env::temp_dir().join(generate_token().unwrap());
    std::fs::create_dir_all(&dir).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = listener.local_addr().unwrap();
    let (sent, mut questions) = tokio::sync::mpsc::unbounded_channel();
    let route = Router::new().route(
        "/api/internal/router-tools/wait_for_user_answer",
        post(
            move |headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["x-multicc-router-capability"], "local-capability");
                let args = &body["arguments"];
                assert_eq!(args["options"], json!(["拒绝", ALLOW_ONCE]));
                let signal = multicc_core::session_question::tool_signal(
                    "session",
                    "first",
                    &multicc_core::js::from_serde(args),
                )
                .unwrap();
                let id = multicc_core::js::to_serde(&signal)["requestId"].clone();
                sent.send(id.clone()).unwrap();
                Json(json!({"ok":true,"requestId":"http-id","result":{
                    "ok":true, "status":"waiting_reply_signal_recorded","request_id":id
                }}))
            },
        ),
    );
    let gateway = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let token = generate_token().unwrap();
    let start = |turn: &str, approved: &str| {
        start_host_exec_server_with_router(
            HostExecServerConfig {
                local_root: dir.clone(),
                remote_root: "/remote".into(),
                file_mode: "remote_mcp".into(),
                token: token.clone(),
                data_root: None,
                before_exec: None,
                after_exec: None,
                secrets: None,
                router: None,
            },
            Some(LocalRouterConfig {
                base_url: format!("http://{endpoint}"),
                capability: "local-capability".into(),
                session_id: "session".into(),
                turn_id: turn.into(),
                approved_question_id: approved.into(),
                origin_dispatch_id: String::new(),
                image_bridge: String::new(),
            }),
        )
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |addr: SocketAddr, body: Value| {
        client
            .post(format!("http://{addr}/exec"))
            .bearer_auth(&token)
            .json(&body)
            .send()
    };
    let (first, handle) = start("first", "").await.unwrap();
    let body = json!({"command":"pwd","cwd":"/tmp"});
    let pending = post(first, body.clone())
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(pending["status"], "awaiting_approval", "{pending}");
    let question = questions.recv().await.unwrap();
    let mut retry = body;
    retry["approvalId"] = pending["approvalId"].clone();
    assert_eq!(
        post(first, retry.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    handle.abort();
    let (other, handle) = start("unrelated", "").await.unwrap();
    assert_eq!(
        post(other, retry.clone()).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    handle.abort();
    let (next, handle) = start("answer", question.as_str().unwrap()).await.unwrap();
    for (field, changed) in [
        ("command", json!("ls")),
        ("cwd", json!("/")),
        ("env", json!({"TEST":"1"})),
    ] {
        let mut modified = retry.clone();
        modified[field] = changed;
        assert_eq!(
            post(next, modified).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
    let (first, second) = tokio::join!(post(next, retry.clone()), post(next, retry.clone()));
    let mut responses = [first.unwrap(), second.unwrap()];
    responses.sort_by_key(|response| response.status());
    let [allowed, denied] = responses;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let approved = allowed.json::<Value>().await.unwrap();
    assert_eq!(approved["exitCode"], 0, "{approved}");
    assert!(approved["stdout"].as_str().unwrap().contains("tmp"));
    assert_eq!(
        post(next, retry).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    handle.abort();
    gateway.abort();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn host_exec_timeout_cascade_is_strictly_increasing() {
    // 级联：server 内核 600s < Client 610s < Host 桥 620s < stdio MCP 630s。
    // 任一外层 <= 内层都会让结构化 `timed_out` 回不来、只剩外层 504。
    let server_ms = multicc_core::host_exec::MAX_TIMEOUT_MS;
    let client_ms = crate::cli_relay_client::HOST_EXEC_CLIENT_TIMEOUT.as_millis() as u64;
    let bridge_ms = crate::cli_relay_bridge::HOST_EXEC_RPC_TIMEOUT.as_millis() as u64;
    let mcp_ms = HOST_MCP_HTTP_TIMEOUT.as_millis() as u64;
    assert!(
        server_ms < client_ms,
        "server {server_ms} !< client {client_ms}"
    );
    assert!(
        client_ms < bridge_ms,
        "client {client_ms} !< bridge {bridge_ms}"
    );
    assert!(bridge_ms < mcp_ms, "bridge {bridge_ms} !< mcp {mcp_ms}");
}

#[tokio::test]
async fn host_view_image_allows_own_session_assist_screenshots_and_blocks_other_sessions() {
    let Some(home) = client_home_dir() else {
        return;
    };
    let nonce = generate_token().unwrap();
    let own_sid = format!("test_own_{}", &nonce[..10]);
    let other_sid = format!("test_other_{}", &nonce[10..20]);
    let own_assist = home.join(".multicc").join("assist").join(&own_sid);
    let other_assist = home.join(".multicc").join("assist").join(&other_sid);
    std::fs::create_dir_all(&own_assist).unwrap();
    std::fs::create_dir_all(&other_assist).unwrap();

    // Minimal valid 1x1 PNG
    let png_1x1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    let own_snap = own_assist.join("snap_1.png");
    let other_snap = other_assist.join("snap_2.png");
    std::fs::write(&own_snap, png_1x1).unwrap();
    std::fs::write(&other_snap, png_1x1).unwrap();

    let ws_dir = std::env::temp_dir().join(format!("multicc-assist-view-{}", &nonce[..10]));
    std::fs::create_dir_all(&ws_dir).unwrap();
    let (addr, handle) = start_host_exec_server_with_router(
        HostExecServerConfig {
            local_root: ws_dir.clone(),
            remote_root: "/remote".into(),
            file_mode: "remote_mcp".into(),
            token: nonce.clone(),
            data_root: None,
            before_exec: None,
            after_exec: None,
            secrets: None,
            router: None,
        },
        Some(LocalRouterConfig {
            base_url: "http://127.0.0.1:12345".into(),
            capability: "local-cap".into(),
            session_id: own_sid,
            turn_id: "turn-1".into(),
            origin_dispatch_id: String::new(),
            approved_question_id: String::new(),
            image_bridge: String::new(),
        }),
    )
    .await
    .unwrap();

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let ok_resp = client
        .post(format!("http://{addr}/fs/view_image"))
        .bearer_auth(&nonce)
        .json(&json!({ "path": own_snap.to_string_lossy() }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let ok_body = ok_resp.json::<Value>().await.unwrap();
    assert_eq!(ok_body["ok"], true, "{ok_body}");

    let deny_resp = client
        .post(format!("http://{addr}/fs/view_image"))
        .bearer_auth(&nonce)
        .json(&json!({ "path": other_snap.to_string_lossy() }))
        .send()
        .await
        .unwrap();
    assert_eq!(deny_resp.status(), StatusCode::FORBIDDEN);

    handle.abort();
    let _ = std::fs::remove_dir_all(&own_assist);
    let _ = std::fs::remove_dir_all(&other_assist);
    let _ = std::fs::remove_dir_all(&ws_dir);
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "real-time regression for the former two-minute deadline"]
async fn host_exec_default_survives_two_minutes() {
    let token = generate_token().unwrap();
    let dir = std::env::temp_dir().join(format!("multicc-host-long-{token}"));
    std::fs::create_dir_all(&dir).unwrap();
    let (addr, handle) = start_host_exec_server(HostExecServerConfig {
        local_root: dir.clone(),
        remote_root: "/remote".into(),
        file_mode: "remote_mcp".into(),
        token: token.clone(),
        data_root: None,
        before_exec: None,
        after_exec: None,
        secrets: None,
        router: None,
    })
    .await
    .unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, body: Value| {
        client
            .post(format!("http://{addr}/{path}"))
            .bearer_auth(&token)
            .json(&body)
            .send()
    };
    let started: Value = post(
        "exec",
        json!({"command":"echo start >> runs; sleep 121; echo done; exit 7"}),
    )
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert_eq!(started["status"], "running", "{started}");
    assert_eq!(started["timedOut"], false);
    let job_id = started["jobId"].as_str().unwrap();
    let done = tokio::time::timeout(Duration::from_secs(150), async {
        loop {
            let poll: Value = post("jobs/poll", json!({"jobId":job_id, "waitMs":55000}))
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if poll["status"] != "running" {
                break poll;
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(done["status"], "done", "{done}");
    assert_eq!(done["exitCode"], 7);
    assert_eq!(done["stdoutTail"], "done\n");
    assert_eq!(
        std::fs::read_to_string(dir.join("runs")).unwrap(),
        "start\n"
    );
    jobs::remove_artifacts(&jobs::jobs_base_dir(&dir, &token).unwrap(), job_id).await;
    handle.abort();
    std::fs::remove_dir_all(dir).unwrap();
}
