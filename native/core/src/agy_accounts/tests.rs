use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "multicc-agy-accounts-{}-{}-{}",
        std::process::id(),
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(file: &Path, value: &serde_json::Value) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, serde_json::to_vec(value).unwrap()).unwrap();
}

fn signed_in_home(home: &Path) {
    let gemini = home.join(".gemini");
    write(
        &gemini.join("oauth_creds.json"),
        &json!({"access_token":"secret-access","refresh_token":"secret-refresh","expiry_date":1893456000000i64}),
    );
    write(
        &gemini.join("google_accounts.json"),
        &json!({"active":"alice@example.com","old":["bob@example.com"]}),
    );
    write(&gemini.join("settings.json"), &json!({"theme":"dark"}));
    write(
        &gemini.join("antigravity-cli/settings.json"),
        &json!({"telemetry":false}),
    );
    // Runtime caches must not be copied.
    fs::create_dir_all(gemini.join("brain/conv-1")).unwrap();
    fs::write(gemini.join("brain/conv-1/message.json"), b"{}").unwrap();
    fs::write(gemini.join("antigravity-cli/cli.log"), b"noise").unwrap();
    fs::write(gemini.join("antigravity-cli/conversations.db"), b"db").unwrap();
}

#[test]
fn account_ids_are_validated_before_any_path_join() {
    assert!(valid_account("0123456789abcdef"));
    assert!(!valid_account("0123456789ABCDEF"));
    assert!(!valid_account("0123456789abcde"));
    assert!(!valid_account("../../etc/passwd"));
    assert!(account_home(Path::new("/tmp/h"), "../../etc").is_none());
    assert!(meta_file(Path::new("/tmp/h"), "zz").is_none());
    assert_eq!(
        account_home(Path::new("/tmp/h"), "0123456789abcdef").unwrap(),
        Path::new("/tmp/h/.multicc/official-accounts/agy/0123456789abcdef.home")
    );
}

#[test]
fn create_makes_an_empty_home_and_metadata() {
    let home = temp_home("create");
    let record = create_account(&home, "  工作号  ", "created").unwrap();
    let id = record["id"].as_str().unwrap();
    assert!(valid_account(id));
    assert_eq!(record["label"], "工作号");
    assert_eq!(record["source"], "created");
    // An empty account has no credentials yet.
    let status = login_status(&home, id);
    assert_eq!(status["loggedIn"], false);
    assert_eq!(status["email"], serde_json::Value::Null);
    assert!(account_home(&home, id).unwrap().is_dir());
    assert!(meta_file(&home, id).unwrap().is_file());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn create_defaults_the_label_and_truncates_long_ones() {
    let home = temp_home("label");
    let blank = create_account(&home, "   ", "created").unwrap();
    assert_eq!(blank["label"], DEFAULT_LABEL);
    let long = "字".repeat(200);
    let record = create_account(&home, &long, "created").unwrap();
    assert_eq!(record["label"].as_str().unwrap().chars().count(), MAX_LABEL);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn import_copies_credentials_and_config_but_not_caches() {
    let home = temp_home("import");
    signed_in_home(&home);
    let record = import_account(&home, "").unwrap();
    let id = record["id"].as_str().unwrap();
    // The label falls back to the imported Google address.
    assert_eq!(record["label"], "alice@example.com");
    let target = account_home(&home, id).unwrap().join(".gemini");
    assert!(target.join("oauth_creds.json").is_file());
    assert!(target.join("google_accounts.json").is_file());
    assert!(target.join("settings.json").is_file());
    assert!(target.join("antigravity-cli/settings.json").is_file());
    assert!(!target.join("brain").exists());
    assert!(!target.join("antigravity-cli/cli.log").exists());
    assert!(!target.join("antigravity-cli/conversations.db").exists());
    let status = login_status(&home, id);
    assert_eq!(status["loggedIn"], true);
    assert_eq!(status["email"], "alice@example.com");
    assert_eq!(status["expiresAt"], 1893456000000i64);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn import_without_a_local_login_fails_and_leaves_nothing_behind() {
    let home = temp_home("import-empty");
    assert!(import_account(&home, "x").is_err());
    let root = account_root(&home);
    let leftovers: Vec<_> = match fs::read_dir(&root) {
        Ok(entries) => entries.flatten().collect(),
        Err(_) => vec![],
    };
    assert!(leftovers.is_empty());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn login_status_never_echoes_tokens() {
    let home = temp_home("secrets");
    signed_in_home(&home);
    let record = import_account(&home, "").unwrap();
    let status = login_status(&home, record["id"].as_str().unwrap());
    let text = serde_json::to_string(&status).unwrap();
    assert!(!text.contains("secret-access"));
    assert!(!text.contains("secret-refresh"));
    assert_eq!(status["email"], "alice@example.com");
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn login_verified_marks_account_without_oauth_creds_as_logged_in() {
    // macOS 网页授权成功后令牌只进钥匙串，`oauth_creds.json` 可能完全不生成。
    // 退出码 0 会把 loginVerifiedAt 写进元数据，状态必须据此显示为已登录。
    let home = temp_home("verified");
    let created = create_account(&home, "网页登录号", "created").unwrap();
    let id = created["id"].as_str().unwrap();
    assert_eq!(login_status(&home, id)["loggedIn"], false);
    assert!(!account_home(&home, id)
        .unwrap()
        .join(".gemini/oauth_creds.json")
        .exists());

    mark_login_verified(&home, id, Some("web@example.com")).unwrap();
    let status = login_status(&home, id);
    assert_eq!(status["loggedIn"], true);
    assert_eq!(status["email"], "web@example.com");
    assert_eq!(status["expiresAt"], serde_json::Value::Null);

    // Metadata is updated in place, not replaced.
    let meta = read_meta(&home, id).unwrap();
    assert_eq!(meta["label"], "网页登录号");
    assert!(meta["loginVerifiedAt"].as_i64().unwrap() > 0);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn empty_account_does_not_inherit_the_machine_keychain_login() {
    // 钥匙串是整机共享的；一个没有任何登录标记的新账号不能被判成已登录，
    // 否则每个空账号都会顶着别人的登录态显示“已登录”。
    let home = temp_home("no-inherit");
    let created = create_account(&home, "空号", "created").unwrap();
    let id = created["id"].as_str().unwrap();
    let status = login_status(&home, id);
    assert_eq!(status["loggedIn"], false);
    assert_eq!(status["email"], serde_json::Value::Null);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn active_round_trips_and_clears_on_delete() {
    let home = temp_home("active");
    let first = create_account(&home, "一号", "created").unwrap();
    let id = first["id"].as_str().unwrap();
    // Nothing is active until it is pinned.
    assert!(active_home(&home).is_none());
    set_active(&home, Some(id)).unwrap();
    assert_eq!(active_id(&home).as_deref(), Some(id));
    assert_eq!(
        active_home(&home).unwrap(),
        account_home(&home, id).unwrap()
    );
    // Clearing the pin sends agy back to the machine's own login.
    set_active(&home, None).unwrap();
    assert!(active_id(&home).is_none());
    set_active(&home, Some(id)).unwrap();
    delete_account(&home, id).unwrap();
    assert!(active_id(&home).is_none());
    assert!(!account_home(&home, id).unwrap().exists());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn setting_an_unknown_or_malformed_account_is_rejected() {
    let home = temp_home("unknown");
    assert_eq!(
        set_active(&home, Some("0123456789abcdef")).unwrap_err(),
        "unknown account"
    );
    assert_eq!(
        set_active(&home, Some("../../etc")).unwrap_err(),
        "invalid account id"
    );
    assert_eq!(
        delete_account(&home, "0123456789abcdef").unwrap_err(),
        "unknown account"
    );
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn list_accounts_is_oldest_first_and_marks_the_active_one() {
    let home = temp_home("list");
    let _older = create_account(&home, "旧号", "created").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    let newer = create_account(&home, "新号", "created").unwrap();
    set_active(&home, Some(newer["id"].as_str().unwrap())).unwrap();
    let listed = list_accounts(&home);
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["label"], "旧号");
    assert_eq!(listed[1]["label"], "新号");
    assert_eq!(listed[0]["active"], false);
    assert_eq!(listed[1]["active"], true);
    assert_eq!(listed[0]["loggedIn"], false);
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn an_empty_root_lists_nothing_and_no_active_account() {
    let home = temp_home("empty");
    assert!(list_accounts(&home).is_empty());
    assert!(active_id(&home).is_none());
    assert!(active_home(&home).is_none());
}

#[test]
fn resolve_home_prefers_explicit_binding_and_fails_closed_when_missing() {
    let home = temp_home("resolve");
    let first = create_account(&home, "一号", "created").unwrap();
    let second = create_account(&home, "二号", "created").unwrap();
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();

    assert!(has_account(&home, first_id));
    assert!(has_account(&home, second_id));
    assert!(!has_account(&home, "ffffffffffffffff"));
    assert!(!has_account(&home, "../../etc"));

    // Unpinned global + no explicit pick → real HOME (Ok(None)).
    assert_eq!(resolve_home(&home, None).unwrap(), None);
    assert_eq!(resolve_home(&home, Some("  ")).unwrap(), None);

    // Explicit binding pins its own account even without global active.
    assert_eq!(
        resolve_home(&home, Some(second_id)).unwrap(),
        account_home(&home, second_id)
    );

    // Global active applies when binding omits account_id, while explicit binding overrides it.
    set_active(&home, Some(first_id)).unwrap();
    assert_eq!(
        resolve_home(&home, None).unwrap(),
        account_home(&home, first_id)
    );
    assert_eq!(
        resolve_home(&home, Some(second_id)).unwrap(),
        account_home(&home, second_id)
    );

    // Deleted or malformed explicit binding must fail closed instead of falling back.
    delete_account(&home, second_id).unwrap();
    assert!(!has_account(&home, second_id));
    assert_eq!(
        resolve_home(&home, Some(second_id)).unwrap_err(),
        "unknown account"
    );
    assert_eq!(
        resolve_home(&home, Some("../../etc")).unwrap_err(),
        "invalid account id"
    );
    // Missing .home directory with lingering meta file also fails closed.
    fs::remove_dir_all(account_home(&home, first_id).unwrap()).unwrap();
    assert!(!has_account(&home, first_id));
    assert_eq!(
        resolve_home(&home, Some(first_id)).unwrap_err(),
        "unknown account"
    );
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn remote_vps_account_crud_resolution_and_activation_work() {
    let home = temp_home("remote-vps");
    let created = create_remote_account(
        &home,
        "新加坡 VPS",
        &json!({
            "sshTarget": "ubuntu@203.0.113.10",
            "sshPort": 2222,
            "fileMode": "mutagen",
            "remoteAgyBin": "/usr/local/bin/agy"
        }),
    )
    .unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["kind"], KIND_REMOTE);
    assert_eq!(created["label"], "新加坡 VPS");
    assert!(has_account(&home, &id));
    // Remote accounts do not create a local `.home` directory.
    assert!(!account_home(&home, &id).unwrap().exists());

    // Explicit resolution returns ResolvedAgyAccount::Remote (no client-side egressBinding).
    match resolve_account(&home, Some(&id)).unwrap().unwrap() {
        ResolvedAgyAccount::Remote {
            id: resolved_id,
            label,
            remote,
        } => {
            assert_eq!(resolved_id, id);
            assert_eq!(label, "新加坡 VPS");
            assert_eq!(remote.ssh_target, "ubuntu@203.0.113.10");
            assert_eq!(remote.ssh_port, Some(2222));
            assert_eq!(remote.file_mode, "mutagen");
        }
        other => panic!("expected Remote, got {other:?}"),
    }

    // Remote accounts reject client-side egress binding updates (egress belongs to Host).
    assert!(update_account_egress(
        &home,
        &id,
        Some(&json!({ "pluginId": "chrome-proxy-launcher", "profileId": "jp-1" }))
    )
    .is_err());

    // Relay share-code import account: token is redacted in list_accounts and re-encoded via get_relay_import_code.
    let relay_created = create_remote_account(
        &home,
        "共享工作号",
        &json!({
            "transport": "relay",
            "relayBaseUrl": "https://vps.example.com/agy-proxy/0123456789abcdef/",
            "relayAuthToken": "mcr1.abcdef0123456789.secret9999",
            "relayShareId": "abcdef0123456789"
        }),
    )
    .unwrap();
    let relay_id = relay_created["id"].as_str().unwrap().to_string();
    assert_eq!(relay_created["remote"]["transport"], "relay");
    assert_eq!(relay_created["remote"]["hasRelayToken"], true);
    assert!(relay_created["remote"].get("relayAuthToken").is_none());

    let listed_all = list_accounts(&home);
    let relay_item = listed_all.iter().find(|a| a["id"] == relay_id).unwrap();
    assert!(relay_item["remote"].get("relayAuthToken").is_none());
    assert_eq!(relay_item["remote"]["hasRelayToken"], true);

    let (code, base) = get_relay_import_code(&home, &relay_id).unwrap();
    assert!(code.starts_with("mcrelay1."));
    assert_eq!(base, "https://vps.example.com/agy-proxy/0123456789abcdef");
    delete_account(&home, &relay_id).unwrap();

    // Can be activated globally and resolved via None.
    set_active(&home, Some(&id)).unwrap();
    assert!(matches!(
        resolve_account(&home, None).unwrap(),
        Some(ResolvedAgyAccount::Remote { .. })
    ));

    // Listing marks it as remote + active + loggedIn.
    let listed = list_accounts(&home);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["kind"], KIND_REMOTE);
    assert_eq!(listed[0]["active"], true);
    assert_eq!(listed[0]["loggedIn"], true);
    assert_eq!(listed[0]["remote"]["sshTarget"], "ubuntu@203.0.113.10");

    // Update switches fileMode to remote_mcp.
    let updated = update_remote_account(
        &home,
        &id,
        Some("东京零落盘 VPS"),
        &json!({
            "sshTarget": "dev@jp.example.com",
            "fileMode": "remote_mcp"
        }),
    )
    .unwrap();
    assert_eq!(updated["label"], "东京零落盘 VPS");
    assert_eq!(updated["remote"]["fileMode"], "remote_mcp");

    // Delete succeeds without `.home` directory and clears active.
    delete_account(&home, &id).unwrap();
    assert!(!has_account(&home, &id));
    assert!(active_id(&home).is_none());
    assert!(resolve_account(&home, Some(&id)).is_err());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn isolation_env_covers_macos_linux_and_windows() {
    let dir = Path::new("/tmp/agy-acct-test");
    let mac = account_isolation_env_for_os(dir, "macos");
    assert_eq!(
        mac.set,
        vec![("HOME".to_owned(), dir.to_string_lossy().into_owned())]
    );
    assert!(mac.unset.is_empty());

    let linux = account_isolation_env_for_os(dir, "linux");
    assert!(linux
        .set
        .iter()
        .any(|(k, v)| k == "HOME" && v == "/tmp/agy-acct-test"));
    assert!(linux
        .set
        .iter()
        .any(|(k, v)| k == "XDG_CONFIG_HOME" && v.ends_with(".config")));
    assert!(linux
        .set
        .iter()
        .any(|(k, v)| k == "XDG_DATA_HOME" && v.ends_with("share")));
    assert!(linux
        .set
        .iter()
        .any(|(k, v)| k == "XDG_CACHE_HOME" && v.ends_with(".cache")));
    assert!(linux.unset.contains(&"DBUS_SESSION_BUS_ADDRESS".to_owned()));
    assert!(linux.unset.contains(&"GNOME_KEYRING_CONTROL".to_owned()));

    let win = account_isolation_env_for_os(dir, "windows");
    assert!(win
        .set
        .iter()
        .any(|(k, v)| k == "HOME" && v == "/tmp/agy-acct-test"));
    assert!(win
        .set
        .iter()
        .any(|(k, v)| k == "USERPROFILE" && v == "/tmp/agy-acct-test"));
    assert!(win
        .set
        .iter()
        .any(|(k, v)| k == "APPDATA" && v.contains("Roaming")));
    assert!(win
        .set
        .iter()
        .any(|(k, v)| k == "LOCALAPPDATA" && v.contains("Local")));
}

#[test]
fn win_cred_owner_and_snapshot_status_detection() {
    let home = temp_home("win-cred-state");
    let root = account_root(&home);
    assert_eq!(win_cred::read_owner(&root), "local");
    let created = create_account(&home, "Win Account", "created").unwrap();
    let id = created["id"].as_str().unwrap();
    let dir = account_home(&home, id).unwrap();
    assert!(!win_cred::has_snapshot(&dir));
    assert_eq!(login_status(&home, id)["loggedIn"], json!(false));

    // 模拟 Windows DPAPI 快照落盘：账号立刻判为已登录且标记 win_dpapi。
    let snap = win_cred::snapshot_path(&dir);
    fs::create_dir_all(snap.parent().unwrap()).unwrap();
    fs::write(&snap, b"encrypted-dpapi-blob").unwrap();
    win_cred::write_owner(&root, id).unwrap();
    assert_eq!(win_cred::read_owner(&root), id);
    assert!(win_cred::has_snapshot(&dir));
    let st = login_status(&home, id);
    assert_eq!(st["loggedIn"], json!(true));
    assert_eq!(st["credential"], json!("win_dpapi"));

    let _ = fs::remove_dir_all(&home);
}

#[cfg(target_os = "macos")]
#[test]
fn create_account_creates_isolated_macos_keychains_and_preserves_host() {
    let home = temp_home("macos-keychains-isolated");
    let host_kc_dir = home.join("Library").join("Keychains");
    fs::create_dir_all(&host_kc_dir).unwrap();
    let sentinel = host_kc_dir.join("login.keychain-db");
    fs::write(&sentinel, b"host-sentinel").unwrap();

    // 1. 新建两个本地账号各自拥有独立的 login.keychain-db（非软链），互不串号。
    let a = create_account(&home, "账号 A", "created").unwrap();
    let b = create_account(&home, "账号 B", "created").unwrap();
    let id_a = a["id"].as_str().unwrap();
    let id_b = b["id"].as_str().unwrap();
    let dir_a = account_home(&home, id_a).unwrap();
    let dir_b = account_home(&home, id_b).unwrap();
    assert!(has_isolated_macos_keychain(&dir_a));
    assert!(has_isolated_macos_keychain(&dir_b));
    assert!(!fs::symlink_metadata(dir_a.join("Library/Keychains"))
        .unwrap()
        .file_type()
        .is_symlink());
    // 新建空账号不能误判已登录。
    assert_eq!(login_status(&home, id_a)["loggedIn"], json!(false));
    assert_eq!(login_status(&home, id_b)["loggedIn"], json!(false));

    // 2. 向账号 A 的独立钥匙串写入凭据后，只有 A 判为已登录（isolated_keychain），B 仍是未登录。
    let status = std::process::Command::new("/usr/bin/security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            KEYCHAIN_SERVICE,
            "-a",
            KEYCHAIN_ACCOUNT,
            "-w",
            "dummy-token-a",
        ])
        .env("HOME", &dir_a)
        .status()
        .unwrap();
    assert!(status.success());
    let st_a = login_status(&home, id_a);
    let st_b = login_status(&home, id_b);
    assert_eq!(st_a["loggedIn"], json!(true));
    assert_eq!(st_a["credential"], json!("isolated_keychain"));
    assert_eq!(st_b["loggedIn"], json!(false));

    // 3. 历史存量账号若仍是软链，prepare_isolated_login_storage 自动将其升级为独立钥匙串。
    let legacy = create_account(&home, "存量软链号", "created").unwrap();
    let legacy_id = legacy["id"].as_str().unwrap();
    let legacy_dir = account_home(&home, legacy_id).unwrap();
    replace_with_macos_keychain_symlink(&home, &legacy_dir).unwrap();
    assert!(fs::symlink_metadata(legacy_dir.join("Library/Keychains"))
        .unwrap()
        .file_type()
        .is_symlink());
    prepare_isolated_login_storage(&home, legacy_id).unwrap();
    assert!(has_isolated_macos_keychain(&legacy_dir));

    // 4. 删除账号后，宿主钥匙串文件毫发无损。
    delete_account(&home, id_a).unwrap();
    delete_account(&home, id_b).unwrap();
    delete_account(&home, legacy_id).unwrap();
    assert!(sentinel.is_file());
    assert_eq!(fs::read(&sentinel).unwrap(), b"host-sentinel");
    let _ = fs::remove_dir_all(&home);
}

#[cfg(target_os = "macos")]
#[test]
fn import_account_copies_acp_auth_state_and_stays_isolated_with_oauth_creds() {
    let home = temp_home("macos-keychains-import");
    let keychains_dir = home.join("Library").join("Keychains");
    fs::create_dir_all(&keychains_dir).unwrap();
    let sentinel = keychains_dir.join("login.keychain-db");
    fs::write(&sentinel, b"sentinel").unwrap();
    let gemini = home.join(".gemini");
    fs::create_dir_all(gemini.join("antigravity-cli/cache")).unwrap();
    fs::write(
        gemini.join("oauth_creds.json"),
        r#"{"access_token":"tok","expiry_date":1900000000000}"#,
    )
    .unwrap();
    fs::write(
        gemini.join("google_accounts.json"),
        r#"{"active":"mac@example.com"}"#,
    )
    .unwrap();
    fs::write(
        gemini.join("antigravity-cli/cache/acp-auth-state.json"),
        r#"{"methodId":"google-oauth"}"#,
    )
    .unwrap();

    let imported = import_account(&home, "Mac OAuth 账号").unwrap();
    let id = imported["id"].as_str().unwrap();
    let dir = account_home(&home, id).unwrap();
    assert!(has_isolated_macos_keychain(&dir));
    assert!(dir
        .join(".gemini/antigravity-cli/cache/acp-auth-state.json")
        .is_file());
    assert_eq!(login_status(&home, id)["loggedIn"], json!(true));

    delete_account(&home, id).unwrap();
    assert!(sentinel.is_file());
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn isolated_account_links_host_agents_skills_and_delete_preserves_host() {
    let home = temp_home("host-skills-link");
    let host_skill = home.join(".agents/skills/multicc-browser");
    fs::create_dir_all(&host_skill).unwrap();
    let skill_md = host_skill.join("SKILL.md");
    fs::write(
        &skill_md,
        "---\nname: multicc-browser\ndescription: test\n---\n",
    )
    .unwrap();

    // 1. 新建隔离账号时自动软链宿主 ~/.agents/skills。
    let created = create_account(&home, "技能账号", "created").unwrap();
    let id = created["id"].as_str().unwrap();
    let dir = account_home(&home, id).unwrap();
    let linked = dir.join(".agents/skills/multicc-browser/SKILL.md");
    assert!(linked.is_file());
    assert_eq!(
        fs::read_to_string(&linked).unwrap(),
        fs::read_to_string(&skill_md).unwrap()
    );

    // 2. 删除软链后通过 resolve_account 自动幂等补齐。
    let _ = remove_symlink_only(&dir.join(".agents/skills"));
    assert!(!linked.exists());
    let _ = resolve_account(&home, Some(id)).unwrap().unwrap();
    assert!(linked.is_file());

    // 3. 删除隔离账号绝不能删除宿主技能目录内容。
    delete_account(&home, id).unwrap();
    assert!(skill_md.is_file());
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn account_name_index_resolves_pinned_active_local_and_fallback() {
    let home = temp_home("name-index");

    // 1. 无隔离账号且无本机邮箱：不输出多余标签。
    let empty = AgyAccountNameIndex::load(&home);
    assert_eq!(empty.resolve(None), None);
    assert_eq!(
        empty.resolve(Some("abcdef1234567890")),
        Some("账号 abcdef".to_owned())
    );

    // 2. 仅有本机 ~/.gemini 邮箱：回落本机邮箱。
    write(
        &home.join(".gemini/google_accounts.json"),
        &json!({"active": "local@example.com"}),
    );
    let local_only = AgyAccountNameIndex::load(&home);
    assert_eq!(
        local_only.resolve(None),
        Some("local@example.com".to_owned())
    );

    // 3. 新建两个隔离账号：显式绑定解析出对应 label；未设全局默认但无本机邮箱时显示「本机默认」。
    let a = create_account(&home, "主力号", "created").unwrap();
    let a_id = a["id"].as_str().unwrap();
    let b = create_account(&home, "备用号", "created").unwrap();
    let b_id = b["id"].as_str().unwrap();
    let _ = fs::remove_file(home.join(".gemini/google_accounts.json"));
    let multi = AgyAccountNameIndex::load(&home);
    assert_eq!(multi.resolve(Some(a_id)), Some("主力号".to_owned()));
    assert_eq!(multi.resolve(Some(b_id)), Some("备用号".to_owned()));
    assert_eq!(multi.resolve(None), Some("本机默认".to_owned()));

    // 4. 设置全局默认后，未绑定会话显示全局默认账号名。
    set_active(&home, Some(b_id)).unwrap();
    let with_active = AgyAccountNameIndex::load(&home);
    assert_eq!(with_active.resolve(None), Some("备用号".to_owned()));
    assert_eq!(with_active.resolve(Some(a_id)), Some("主力号".to_owned()));

    // 5. metadata_watch_paths 包含 active.json 与账号元数据路径。
    let watched = metadata_watch_paths(&home);
    assert!(watched.contains(&active_file(&home)));
    assert!(watched.contains(&meta_file(&home, a_id).unwrap()));
    let _ = fs::remove_dir_all(&home);
}

#[test]
fn agy_account_lines_have_their_own_ids() {
    let line = account_line_id("008c8b7ced2cdeb9");
    assert_eq!(line, "agy-native:agy:008c8b7ced2cdeb9");
    assert_eq!(line_account(&line), Some("008c8b7ced2cdeb9"));
    // The bare lane line names no account, and neither does anything else.
    assert_eq!(line_account("agy-native:agy"), None);
    assert_eq!(line_account("agy-native:agy:not-an-account"), None);
    assert_eq!(line_account("claude-official-008c8b7ced2cdeb9"), None);
}

#[test]
fn switching_active_account_syncs_host_terminal_login_and_restores_on_deactivate() {
    let home = temp_home("host-sync");
    // 宿主终端原有登录态。
    write(
        &home.join(".gemini/google_accounts.json"),
        &json!({"active":"host@example.com"}),
    );
    write(
        &home.join(".gemini/oauth_creds.json"),
        &json!({"access_token":"host-token"}),
    );
    fs::create_dir_all(home.join(".gemini/antigravity-cli/cache")).unwrap();
    fs::write(
        home.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        b"{\"token\":\"host\"}",
    )
    .unwrap();
    fs::write(
        home.join(".gemini/antigravity-cli/cache/acp-auth-state.json"),
        b"{\"methodId\":\"oauth-personal\"}",
    )
    .unwrap();

    let read_json = |path: &Path| -> serde_json::Value {
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };

    let a = create_account(&home, "账号 A", "created").unwrap();
    let a_id = a["id"].as_str().unwrap();
    let a_dir = account_home(&home, a_id).unwrap();
    write(
        &a_dir.join(".gemini/google_accounts.json"),
        &json!({"active":"a@example.com"}),
    );
    write(
        &a_dir.join(".gemini/antigravity-cli/antigravity-oauth-token"),
        &json!({"token":"a"}),
    );

    let b = create_account(&home, "账号 B", "created").unwrap();
    let b_id = b["id"].as_str().unwrap();
    let b_dir = account_home(&home, b_id).unwrap();
    write(
        &b_dir.join(".gemini/oauth_creds.json"),
        &json!({"access_token":"b-token"}),
    );

    // 切到 A：宿主文件换成 A 的；A 没有的文件从宿主清掉，不残留旧账号登录。
    set_active(&home, Some(a_id)).unwrap();
    assert_eq!(
        read_json(&home.join(".gemini/google_accounts.json"))["active"],
        "a@example.com"
    );
    assert_eq!(
        read_json(&home.join(".gemini/antigravity-cli/antigravity-oauth-token"))["token"],
        "a"
    );
    assert!(!home.join(".gemini/oauth_creds.json").exists());
    assert!(!home
        .join(".gemini/antigravity-cli/cache/acp-auth-state.json")
        .exists());
    assert!(host_login::has_backup(&home));

    // 再切到 B：备份仍是宿主原始登录，不被 A 覆盖。
    set_active(&home, Some(b_id)).unwrap();
    assert_eq!(
        read_json(&home.join(".gemini/oauth_creds.json"))["access_token"],
        "b-token"
    );
    assert!(!home.join(".gemini/google_accounts.json").exists());
    assert!(host_login::has_backup(&home));

    // 切回本机 agy 登录：宿主文件恢复原样，备份清除。
    set_active(&home, None).unwrap();
    assert_eq!(
        read_json(&home.join(".gemini/google_accounts.json"))["active"],
        "host@example.com"
    );
    assert_eq!(
        read_json(&home.join(".gemini/oauth_creds.json"))["access_token"],
        "host-token"
    );
    assert_eq!(
        read_json(&home.join(".gemini/antigravity-cli/antigravity-oauth-token"))["token"],
        "host"
    );
    assert!(home
        .join(".gemini/antigravity-cli/cache/acp-auth-state.json")
        .is_file());
    assert!(!host_login::has_backup(&home));
    let _ = fs::remove_dir_all(&home);
}

#[cfg(target_os = "macos")]
#[test]
fn switching_active_account_swaps_host_macos_keychain_and_restores_backup() {
    let home = temp_home("host-kc-sync");
    let kc_dir = home.join("Library/Keychains");
    fs::create_dir_all(&kc_dir).unwrap();
    let kc = kc_dir.join("login.keychain-db");
    assert!(std::process::Command::new("/usr/bin/security")
        .args(["create-keychain", "-p", ""])
        .arg(&kc)
        .status()
        .unwrap()
        .success());
    assert!(std::process::Command::new("/usr/bin/security")
        .args(["unlock-keychain", "-p", ""])
        .arg(&kc)
        .status()
        .unwrap()
        .success());

    let add = |target_home: &Path, secret: &str| {
        let status = std::process::Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
                "-w",
                secret,
            ])
            .env("HOME", target_home)
            .status()
            .unwrap();
        assert!(status.success());
    };
    let read = |target_home: &Path| -> Option<String> {
        let out = std::process::Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                KEYCHAIN_SERVICE,
                "-a",
                KEYCHAIN_ACCOUNT,
                "-w",
            ])
            .env("HOME", target_home)
            .output()
            .unwrap();
        if !out.status.success() {
            return None;
        }
        Some(
            String::from_utf8_lossy(&out.stdout)
                .trim_end_matches(&['\r', '\n'][..])
                .to_owned(),
        )
    };

    add(&home, "go-keyring-base64:host-secret");
    let a = create_account(&home, "账号 A", "created").unwrap();
    let a_id = a["id"].as_str().unwrap();
    let a_dir = account_home(&home, a_id).unwrap();
    add(&a_dir, "go-keyring-base64:account-a");
    let b = create_account(&home, "账号 B", "created").unwrap();
    let b_id = b["id"].as_str().unwrap();
    let b_dir = account_home(&home, b_id).unwrap();
    add(&b_dir, "go-keyring-base64:account-b");

    // 切到 A：宿主钥匙串换成 A 的凭据，A 自己的隔离钥匙串保持不变。
    set_active(&home, Some(a_id)).unwrap();
    assert_eq!(read(&home).as_deref(), Some("go-keyring-base64:account-a"));
    assert_eq!(read(&a_dir).as_deref(), Some("go-keyring-base64:account-a"));

    // 再切到 B：宿主钥匙串跟到 B。
    set_active(&home, Some(b_id)).unwrap();
    assert_eq!(read(&home).as_deref(), Some("go-keyring-base64:account-b"));

    // 切回本机 agy 登录：恢复宿主原始钥匙串凭据。
    set_active(&home, None).unwrap();
    assert_eq!(
        read(&home).as_deref(),
        Some("go-keyring-base64:host-secret")
    );
    assert!(!host_login::has_backup(&home));
    let _ = fs::remove_dir_all(&home);
}
