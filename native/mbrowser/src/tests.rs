use crate::actions::{normalize_url, PAGE_COMMANDS};
use crate::chrome;
use crate::cli::{camel, command_args, parse_args, LIFECYCLE_COMMANDS, USAGE};
use crate::gateway;
use crate::isolation::{
    daemon_name, host_of, is_isolation_plugin, parse_iso_ref, profile_sites, route_target, site_of,
    IsoEnvironment, SiteStat,
};
use crate::keys::{key_event_params, parse_chord_for_platform, MOD_CTRL, MOD_META, MOD_SHIFT};
use crate::paths as P;
use crate::registry::domain_from_url;
use crate::seed::to_cookie_param;
use crate::snapshot::{
    name_of, node_value, property_map, render_snapshot, role_of, FrameInput, SnapshotOptions,
    DROP_ROLES, INTERACTIVE_ROLES, TRUNCATION_MARKER,
};
use rusqlite::Connection;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::sync::OnceLock;

fn env_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

#[test]
fn cli_camel_and_parse_args() {
    assert_eq!(camel("max-chars"), "maxChars");
    assert_eq!(camel("cdp-url"), "cdpUrl");

    let p = parse_args(&[
        "click".into(),
        "--xy".into(),
        "10".into(),
        "20".into(),
        "--double".into(),
    ])
    .unwrap();
    assert_eq!(p.positional, vec!["click"]);
    assert_eq!(p.flags.get("xy"), Some(&json!([10.0, 20.0])));
    assert!(p.flag_bool("double"));

    let p2 = parse_args(&["click".into(), "--xy=12,34".into(), "extra".into()]).unwrap();
    assert_eq!(p2.flags.get("xy"), Some(&json!([12.0, 34.0])));
    assert_eq!(p2.positional, vec!["click", "extra"]);

    let p3 = parse_args(&["click".into(), "--xy".into(), "-3".into(), "40".into()]).unwrap();
    assert_eq!(p3.flags.get("xy"), Some(&json!([-3.0, 40.0])));

    assert_eq!(
        parse_args(&["click".into(), "--xy".into(), "abc".into(), "1".into()])
            .unwrap_err()
            .code,
        "usage"
    );
    assert_eq!(
        parse_args(&["snapshot".into(), "--interactive=yes".into()])
            .unwrap_err()
            .code,
        "usage"
    );
    assert_eq!(
        parse_args(&["snapshot".into(), "--max-chars=".into()])
            .unwrap_err()
            .code,
        "usage"
    );
    assert_eq!(
        parse_args(&["snapshot".into(), "--unknown".into()])
            .unwrap_err()
            .code,
        "usage"
    );

    let p4 = parse_args(&["eval".into(), "--".into(), "--not-a-flag".into()]).unwrap();
    assert_eq!(p4.positional, vec!["eval", "--not-a-flag"]);
}

#[test]
fn cli_usage_layout_and_command_disjointness() {
    let page_set: HashSet<&str> = PAGE_COMMANDS.iter().copied().collect();
    for lc in LIFECYCLE_COMMANDS {
        assert!(!page_set.contains(lc), "command {lc} in both sets");
    }
    for line in [
        "usage: mbrowser <command> [args] [-p NAME] [--json] [--tab TARGET]",
        "  open URL [--new-tab|--new-window]",
        "  snapshot [--interactive] [--max-chars N]",
        "  click REF | --xy X Y [--double] [--right]",
        "  type REF TEXT [--clear] [--submit]",
        "  press KEY",
        "  select REF VALUE",
        "  hover REF",
        "  scroll [up|down|left|right] [PX] [--ref REF]",
        "  upload REF FILE...",
        "  screenshot [OUT] [--full] [--ref REF]",
        "  text [--ref REF] [--max-chars N]",
        "  eval JS",
        "  wait [--text T] [--selector CSS] [--load] [--idle] [--ms N] [--timeout S]",
        "  back | forward | reload",
        "  tabs | tab TARGET | close [TARGET]",
        "  dialog accept|dismiss [TEXT]",
        "  ping",
        "  attach NAME --cdp-url http://127.0.0.1:PORT",
        "  stop [NAME|--all] [--keep-chrome]",
    ] {
        assert!(
            USAGE.lines().any(|l| l == line),
            "missing USAGE line: {line}"
        );
    }
}

#[test]
fn cli_command_args_mapping() {
    assert_eq!(
        command_args("scroll", &["up".into(), "300".into()]),
        json!({ "direction": "up", "px": "300" })
    );
    assert_eq!(
        command_args("scroll", &["450".into()]),
        json!({ "direction": "down", "px": "450" })
    );
    assert_eq!(
        command_args("type", &["e1".into(), "hello".into(), "world".into()]),
        json!({ "ref": "e1", "text": "hello world" })
    );
    assert_eq!(
        command_args("dialog", &["dismiss".into(), "nah".into()]),
        json!({ "decision": "dismiss", "text": "nah" })
    );
}

#[test]
fn snapshot_rendering_refs_frames_and_truncation() {
    let drop_set: HashSet<&str> = DROP_ROLES.iter().copied().collect();
    for r in INTERACTIVE_ROLES {
        assert!(!drop_set.contains(r));
    }

    assert_eq!(role_of(&json!({ "role": { "value": "button" } })), "button");
    assert_eq!(
        name_of(&json!({ "name": { "value": "  Hi\n  there " } })),
        "Hi there"
    );
    assert_eq!(node_value(&json!({ "value": { "value": 42 } })), "42");
    let pm = property_map(&json!({
        "properties": [{ "name": "checked", "value": { "value": "true" } }]
    }));
    assert_eq!(pm.get("checked"), Some(&json!("true")));

    let nodes = vec![
        json!({ "nodeId": "1", "role": { "value": "RootWebArea" }, "childIds": ["2", "3", "4", "5"] }),
        json!({ "nodeId": "2", "parentId": "1", "role": { "value": "heading" }, "name": { "value": "Title" }, "properties": [{ "name": "level", "value": { "value": 2 } }] }),
        json!({ "nodeId": "3", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Save" }, "backendDOMNodeId": 10 }),
        json!({ "nodeId": "4", "parentId": "1", "role": { "value": "button" }, "name": { "value": "Save" }, "backendDOMNodeId": 11 }),
        json!({ "nodeId": "5", "parentId": "1", "role": { "value": "generic" }, "childIds": ["6", "7"] }),
        json!({ "nodeId": "6", "parentId": "5", "role": { "value": "StaticText" }, "name": { "value": "Hello" } }),
        json!({ "nodeId": "7", "parentId": "5", "role": { "value": "StaticText" }, "name": { "value": "World" } }),
    ];
    let frame = FrameInput {
        name: "child".into(),
        url: "https://sub.example.com".into(),
        nodes: vec![json!({
            "nodeId": "1",
            "role": { "value": "link" },
            "name": { "value": "Inside" },
            "backendDOMNodeId": 99
        })],
        cross_origin: false,
    };
    let xo = FrameInput {
        name: "ads".into(),
        url: "https://ads.example.com".into(),
        nodes: vec![],
        cross_origin: true,
    };

    let out = render_snapshot(
        &nodes,
        &[frame, xo],
        &SnapshotOptions {
            interactive: false,
            max_chars: None,
            page: "Demo".into(),
            url: "https://example.com".into(),
            tab: Some("abcd1234".into()),
            header: true,
        },
    );
    assert!(out
        .text
        .starts_with("page: Demo — https://example.com  [tab abcd1234]"));
    assert!(out.text.contains("heading \"Title\" [level=2]"));
    assert!(out.text.contains("button \"Save\" [e1]"));
    assert!(out.text.contains("button \"Save\" [e2]"));
    assert!(out.text.contains("text \"Hello World\""));
    assert!(out.text.contains("link \"Inside\" [e3]"));
    assert!(out
        .text
        .contains("iframe \"ads\" (cross-origin, not expanded)"));
    assert_eq!(out.refs["e1"].nth, 0);
    assert_eq!(out.refs["e2"].nth, 1);
    assert_eq!(out.refs["e3"].backend_dom_node_id, 99);

    let inter = render_snapshot(
        &nodes,
        &[],
        &SnapshotOptions {
            interactive: true,
            ..Default::default()
        },
    );
    assert_eq!(inter.text, "button \"Save\" [e1]\nbutton \"Save\" [e2]");

    let long_nodes = vec![json!({
        "nodeId": "1",
        "role": { "value": "StaticText" },
        "name": { "value": "a".repeat(500) }
    })];
    let trunc = render_snapshot(
        &long_nodes,
        &[],
        &SnapshotOptions {
            max_chars: Some(50), // clamped to 200
            header: true,
            page: "x".repeat(300),
            ..Default::default()
        },
    );
    assert!(trunc.truncated);
    assert!(trunc.text.ends_with(TRUNCATION_MARKER));
}

#[test]
fn keys_chord_parsing_and_commands() {
    let mac = parse_chord_for_platform("CmdOrCtrl+a", true).unwrap();
    assert_eq!(mac.modifiers, MOD_META);
    assert_eq!(mac.commands, Some(vec!["selectAll".to_string()]));
    assert!(mac.text.is_none());

    let lin = parse_chord_for_platform("CmdOrCtrl+c", false).unwrap();
    assert_eq!(lin.modifiers, MOD_CTRL);
    assert_eq!(lin.commands, Some(vec!["copy".to_string()]));

    let shift_a = parse_chord_for_platform("Shift+a", true).unwrap();
    assert_eq!(shift_a.modifiers, MOD_SHIFT);
    assert_eq!(shift_a.text.as_deref(), Some("A"));
    let ev = key_event_params(&shift_a, "keyDown");
    assert_eq!(ev["text"], json!("A"));
    assert!(ev.get("unmodifiedText").is_none());

    let enter = parse_chord_for_platform("enter", true).unwrap();
    assert_eq!(enter.virtual_key_code, 13);
    assert_eq!(enter.text.as_deref(), Some("\r"));
}

#[test]
fn paths_validation_and_urls() {
    assert!(P::validate_name("main"));
    assert!(P::validate_name("shop-us_1"));
    assert!(!P::validate_name(""));
    assert!(!P::validate_name("-bad"));
    assert!(!P::validate_name("a/b"));
    assert!(!P::validate_name(&"a".repeat(65)));

    assert_eq!(
        domain_from_url("https://User:Pass@Sub.Example.COM/p?q=1"),
        Some("sub.example.com".into())
    );
    assert_eq!(domain_from_url("about:blank"), None);
    assert_eq!(domain_from_url("javascript:alert(1)"), None);

    assert_eq!(normalize_url("example.com").unwrap(), "https://example.com");
    assert_eq!(
        normalize_url("localhost:3000").unwrap(),
        "http://localhost:3000"
    );
    assert_eq!(normalize_url("about:blank").unwrap(), "about:blank");
}

#[test]
fn gateway_redaction_and_refusal_codes() {
    assert_eq!(
        gateway::redact("ws://127.0.0.1:9999/cdp/secret-token?activePort=default"),
        "ws://127.0.0.1:9999/cdp/<token>?activePort=default"
    );
    let err = gateway::refusal_from_close(
        r#"{"ok":false,"error":"chrome_cooldown","detail":"waiting","retryAfterMs":2500}"#,
    )
    .unwrap();
    assert_eq!(err.code, "chrome_cooldown");
    assert!(err.message.contains("retry after 3s"));
    assert!(err.message.contains("do not loop"));

    let ep = gateway::endpoint_url(
        "ws://127.0.0.1:1/cdp/tok",
        Some("default"),
        None,
        Some("mbrowser-main"),
        Some(600.0),
    );
    assert_eq!(
        ep,
        "ws://127.0.0.1:1/cdp/tok?activePort=default&lane=mbrowser-main&ttl=600"
    );
}

#[test]
fn isolation_sites_routing_and_sqlite() {
    assert_eq!(site_of("seller-us.tiktok.com"), "tiktok.com");
    assert_eq!(site_of("foo.bar.co.uk"), "bar.co.uk");
    assert_eq!(site_of("127.0.0.1"), "127.0.0.1");
    assert_eq!(
        host_of("https://Shop.Example.COM/a").unwrap(),
        "shop.example.com"
    );
    assert!(host_of("about:blank").is_err());

    let r1 = parse_iso_ref("iso:shop-1").unwrap();
    assert_eq!(r1.plugin_id, None);
    assert_eq!(r1.profile_id, "shop-1");
    let r2 = parse_iso_ref("iso:chrome-proxy-launcher/shop-1").unwrap();
    assert_eq!(r2.plugin_id.as_deref(), Some("chrome-proxy-launcher"));
    assert!(parse_iso_ref("iso:a/b/c").is_err());
    assert!(daemon_name("chrome-proxy-launcher", "shop").starts_with("iso-"));

    assert!(is_isolation_plugin(
        &json!({ "commands": ["list", "launch", "browser-read"] })
    ));
    assert!(!is_isolation_plugin(&json!({ "commands": ["list"] })));

    // Test real SQLite History + Cookies immutable read
    let tmp = std::env::temp_dir().join(format!("mbrowser-test-sql-{}", P::uuid_v4()));
    let def_dir = tmp.join("Default");
    fs::create_dir_all(&def_dir).unwrap();
    {
        let h = Connection::open(def_dir.join("History")).unwrap();
        h.execute("CREATE TABLE urls (url TEXT, visit_count INTEGER)", [])
            .unwrap();
        h.execute(
            "INSERT INTO urls VALUES ('https://seller-us.tiktok.com/home', 5), ('https://ads.tiktok.com/x', 2)",
            [],
        )
        .unwrap();
        let c = Connection::open(def_dir.join("Cookies")).unwrap();
        c.execute("CREATE TABLE cookies (host_key TEXT)", [])
            .unwrap();
        c.execute(
            "INSERT INTO cookies VALUES ('.tiktok.com'), ('.doubleclick.net')",
            [],
        )
        .unwrap();
    }
    let res = profile_sites(&tmp);
    let _ = fs::remove_dir_all(&tmp);
    let sites = res.sites.unwrap();
    assert_eq!(sites[0].site, "tiktok.com");
    assert_eq!(sites[0].visits, 7);
    assert_eq!(sites[0].cookies, 1);

    let env1 = IsoEnvironment {
        env_ref: "iso:shop".into(),
        plugin_id: "cpl".into(),
        plugin_name: "CPL".into(),
        id: "shop".into(),
        account: "Shop".into(),
        note: None,
        egress: None,
        running: true,
        pid: Some(1),
        control: "agent".into(),
        port: None,
        ws_url: Some("pipe:///tmp/x".into()),
        user_data_dir: "/tmp".into(),
        sites,
        sites_reason: None,
        source_revision: Some(json!({ "confidence": "public_metadata" })),
    };
    assert!(env1.public_json().get("sourceRevision").is_none());

    // tiktok.com hits visits > 0 -> routes to iso:shop
    let rd = route_target(
        "https://seller-us.tiktok.com",
        std::slice::from_ref(&env1),
        "main",
    )
    .unwrap();
    assert_eq!(rd.kind, "isolation");
    assert_eq!(rd.choice.as_deref(), Some("iso:shop"));

    // doubleclick.net has only ad cookie while profile has real visits -> falls back to main
    let rd_ad = route_target(
        "https://doubleclick.net",
        std::slice::from_ref(&env1),
        "main",
    )
    .unwrap();
    assert_eq!(rd_ad.kind, "fallback");
    assert_eq!(rd_ad.choice.as_deref(), Some("main"));

    // Ambiguous with 2 environments
    let mut env2 = env1.clone();
    env2.env_ref = "iso:shop2".into();
    env2.sites = vec![SiteStat {
        site: "tiktok.com".into(),
        visits: 1,
        cookies: 0,
    }];
    let rd_amb = route_target("https://tiktok.com", &[env1, env2], "main").unwrap();
    assert_eq!(rd_amb.kind, "ambiguous");
    assert!(rd_amb.choice.is_none());
}

#[test]
fn seed_cookie_filtering_and_chrome_args() {
    let session_cookie = to_cookie_param(&json!({
        "name": "sid",
        "value": "abc",
        "domain": ".example.com",
        "session": true,
        "expires": 9999999,
        "size": 12
    }))
    .unwrap();
    assert!(session_cookie.get("expires").is_none());
    assert!(session_cookie.get("size").is_none());

    let persistent = to_cookie_param(&json!({
        "name": "tok",
        "value": "xyz",
        "domain": ".example.com",
        "session": false,
        "expires": 1800000000.0
    }))
    .unwrap();
    assert_eq!(persistent.get("expires"), Some(&json!(1800000000.0)));

    let args = chrome::chrome_args(std::path::Path::new("/tmp/p"), true, true, &[]);
    assert!(args.iter().any(|a| a == "--headless=new"));
    assert!(args.iter().any(|a| a == "--use-mock-keychain"));
    assert_eq!(args.last().map(String::as_str), Some("about:blank"));

    let mut env = HashMap::new();
    env.insert(
        "MULTICC_GATEWAY_BIN".into(),
        "/opt/multicc/bin/multicc-gateway".into(),
    );
    let cands = gateway::binary_candidates(&env);
    assert!(cands
        .iter()
        .any(|p| p == std::path::Path::new("/opt/multicc/bin/multicc-cdpd")));
}

#[test]
fn policy_engine_domains_commands_and_defaults() {
    use crate::policy::{domain_matches, extract_host, Policy};

    // Wildcard & case normalization
    assert!(domain_matches("example.com", "*.example.com"));
    assert!(domain_matches("sub.example.com", "*.example.com"));
    assert!(domain_matches("a.b.EXAMPLE.COM.", "*.example.com"));
    assert!(!domain_matches("notexample.com", "*.example.com"));
    assert!(domain_matches("localhost", "LOCALHOST"));
    assert_eq!(
        extract_host("https://Shop.Example.COM:8443/path?x=1").as_deref(),
        Some("shop.example.com")
    );

    // Missing policy file -> permissive default
    let missing_path =
        std::env::temp_dir().join(format!("mbrowser-policy-missing-{}.json", P::uuid_v4()));
    let default_pol = Policy::load_from_path(&missing_path).unwrap();
    assert!(default_pol.is_unrestricted());
    default_pol
        .check_navigation_url("https://anything.test", "open")
        .unwrap();
    default_pol
        .check_secret_fill("https://anything.test")
        .unwrap();

    // Load real policy JSON
    let tmp_policy =
        std::env::temp_dir().join(format!("mbrowser-policy-test-{}.json", P::uuid_v4()));
    fs::write(
        &tmp_policy,
        r#"{
            "allowedDomains": ["*.example.com", "localhost"],
            "blockedDomains": ["evil.example.com", "blocked.test"],
            "readOnlyDomains": ["bank.example.com"],
            "blockedCommands": ["eval"],
            "allowSecretFillDomains": ["login.example.com", "*.trusted.example.com"]
        }"#,
    )
    .unwrap();
    let pol = Policy::load_from_path(&tmp_policy).unwrap();
    let _ = fs::remove_file(&tmp_policy);

    assert!(!pol.is_unrestricted());
    // Allowed vs not allowed vs blocked
    pol.check_navigation_url("https://app.example.com/home", "open")
        .unwrap();
    pol.check_navigation_url("http://localhost:3000", "open")
        .unwrap();
    let blocked_err = pol
        .check_navigation_url("https://evil.example.com/x", "open")
        .unwrap_err();
    assert_eq!(blocked_err.code, "policy_blocked");
    assert!(blocked_err.message.contains("policy-blocked"));

    let unallowed_err = pol
        .check_navigation_url("https://other.org/", "fetch-md")
        .unwrap_err();
    assert_eq!(unallowed_err.code, "policy_blocked");

    // Blocked command
    let eval_err = pol
        .check_page_action("eval", "https://app.example.com", true)
        .unwrap_err();
    assert_eq!(eval_err.code, "policy_blocked");

    // Read-only domain allows reads, blocks mutations
    pol.check_page_action("snapshot", "https://bank.example.com/acct", false)
        .unwrap();
    pol.check_page_action("tools", "https://bank.example.com/acct", false)
        .unwrap();
    let ro_err = pol
        .check_page_action("click", "https://bank.example.com/acct", true)
        .unwrap_err();
    assert_eq!(ro_err.code, "policy_blocked");

    // Secret fill allowlist
    pol.check_secret_fill("https://login.example.com/signin")
        .unwrap();
    pol.check_secret_fill("https://sso.trusted.example.com/auth")
        .unwrap();
    let sec_err = pol
        .check_secret_fill("https://app.example.com/form")
        .unwrap_err();
    assert_eq!(sec_err.code, "policy_blocked");
    // Read-only domain also blocks secret fill
    let sec_ro_err = pol
        .check_secret_fill("https://bank.example.com/login")
        .unwrap_err();
    assert_eq!(sec_ro_err.code, "policy_blocked");

    // Invalid JSON fails closed
    let bad_policy =
        std::env::temp_dir().join(format!("mbrowser-policy-bad-{}.json", P::uuid_v4()));
    fs::write(&bad_policy, "{not valid json").unwrap();
    assert_eq!(
        Policy::load_from_path(&bad_policy).unwrap_err().code,
        "policy_error"
    );
    let _ = fs::remove_file(&bad_policy);
}

#[test]
fn secrets_vault_loading_symlink_rejection_and_redaction() {
    use crate::secrets::{load_secret_from_path, validate_secret_name, SecretString};

    // Redaction check
    let s = SecretString::new("super-secret-value-999".to_string());
    assert_eq!(format!("{s}"), "[REDACTED]");
    assert_eq!(format!("{s:?}"), "[REDACTED]");
    assert_eq!(s.char_len(), 22);
    assert_eq!(s.as_str(), "super-secret-value-999");

    // Name validation
    assert!(validate_secret_name("MY_API_KEY-1.prod").is_ok());
    assert!(validate_secret_name("").is_err());
    assert!(validate_secret_name("../etc/passwd").is_err());
    assert!(validate_secret_name("bad name").is_err());

    let dir = std::env::temp_dir().join(format!("mbrowser-vault-test-{}", P::uuid_v4()));
    fs::create_dir_all(&dir).unwrap();
    let vault_file = dir.join("secrets.json");

    // Missing file
    let missing_err = load_secret_from_path(&vault_file, "MY_PASS").unwrap_err();
    assert_eq!(missing_err.code, "secret_not_found");

    // Valid exact array schema
    fs::write(
        &vault_file,
        r#"[
            {"name": "DB_PASS", "value": "p@ssw0rd!", "createdAt": "2026-01-01T00:00:00Z"},
            {"name": "API_TOKEN", "value": "tok_live_xyz"}
        ]"#,
    )
    .unwrap();

    let loaded = load_secret_from_path(&vault_file, "DB_PASS").unwrap();
    assert_eq!(loaded.as_str(), "p@ssw0rd!");
    assert_eq!(loaded.char_len(), 9);

    let not_found = load_secret_from_path(&vault_file, "UNKNOWN_KEY").unwrap_err();
    assert_eq!(not_found.code, "secret_not_found");
    assert!(!not_found.message.contains("p@ssw0rd!"));

    // Symlink rejection
    #[cfg(unix)]
    {
        let link_path = dir.join("secrets-link.json");
        std::os::unix::fs::symlink(&vault_file, &link_path).unwrap();
        let sym_err = load_secret_from_path(&link_path, "DB_PASS").unwrap_err();
        assert_eq!(sym_err.code, "vault_error");
        assert!(sym_err.message.contains("symlink"));
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn recipe_crud_traversal_vars_steps_and_anchor_matching() {
    use crate::recipe::{
        delete_recipe_in, list_recipes_in, load_recipe_in, match_anchor_in_ax_nodes,
        normalize_step, parse_var_assignments, save_recipe_in, substitute_vars,
        validate_recipe_name, SemanticAnchor,
    };

    // Name validation & path traversal rejection
    assert!(validate_recipe_name("checkout.v1_prod-2").is_ok());
    for bad in ["", ".", "..", "../evil", "a/b", "a..b", "bad name"] {
        assert_eq!(validate_recipe_name(bad).unwrap_err().code, "usage");
    }

    // CRUD in isolated temp dir
    let dir = std::env::temp_dir().join(format!("mbrowser-recipes-test-{}", P::uuid_v4()));
    let steps = vec![
        json!({ "cmd": "open", "url": "https://example.com/{{path}}" }),
        json!({
            "cmd": "click",
            "target": "@e1",
            "anchor": { "role": "button", "name": "Submit" }
        }),
    ];
    let saved = save_recipe_in(
        &dir,
        "login-flow",
        steps,
        Some("Test login".into()),
        Some("https://example.com/*".into()),
    )
    .unwrap();
    assert_eq!(saved["ok"], true);
    assert_eq!(saved["steps"], 2);

    let listed = list_recipes_in(&dir).unwrap();
    assert_eq!(listed["count"], 1);
    assert_eq!(listed["recipes"][0]["name"], "login-flow");

    let loaded = load_recipe_in(&dir, "login-flow").unwrap();
    assert_eq!(loaded.name, "login-flow");
    assert_eq!(loaded.description.as_deref(), Some("Test login"));
    assert_eq!(loaded.steps.len(), 2);

    let deleted = delete_recipe_in(&dir, "login-flow").unwrap();
    assert_eq!(deleted["deleted"], "login-flow");
    assert_eq!(
        load_recipe_in(&dir, "login-flow").unwrap_err().code,
        "not_found"
    );
    let _ = fs::remove_dir_all(&dir);

    // Var substitution
    let vars = parse_var_assignments(&["host=shop.test".into(), "q=a=b".into()]).unwrap();
    let templ = json!({
        "cmd": "open",
        "url": "https://{{host}}/search?q={{q}}",
        "nested": ["{{ host }}", "{{missing}}"]
    });
    let non_strict = substitute_vars(&templ, &vars, false).unwrap();
    assert_eq!(non_strict["url"], "https://shop.test/search?q=a=b");
    assert_eq!(non_strict["nested"][0], "shop.test");
    assert_eq!(non_strict["nested"][1], "{{missing}}");
    assert_eq!(
        substitute_vars(&templ, &vars, true).unwrap_err().code,
        "usage"
    );

    // Step normalization (canonical + ergonomic shorthands)
    let s1 = normalize_step(&json!({
        "cmd": "click",
        "args": ["@e1"],
        "flags": { "double": true }
    }))
    .unwrap();
    assert_eq!(s1.cmd, "click");
    assert_eq!(s1.args["ref"], "@e1");
    assert_eq!(s1.args["double"], true);

    let s2 = normalize_step(&json!({
        "cmd": "type",
        "target": "@e2",
        "text": "hello",
        "clear": true
    }))
    .unwrap();
    assert_eq!(s2.args["ref"], "@e2");
    assert_eq!(s2.args["text"], "hello");
    assert_eq!(s2.args["clear"], true);

    let s3 = normalize_step(&json!({
        "cmd": "fill-secret",
        "target": "@e3",
        "secret": "MY_PASS"
    }))
    .unwrap();
    assert_eq!(s3.cmd, "fill-secret");
    assert_eq!(s3.args["ref"], "@e3");
    assert_eq!(s3.args["secret"], "MY_PASS");

    assert!(normalize_step(&json!({ "cmd": "batch", "steps": [] })).is_err());

    // Semantic anchor AX matching: exact first, then substring, case-insensitive role, skip ignored
    let ax_nodes = vec![
        json!({ "nodeId": "1", "ignored": true, "backendDOMNodeId": 10, "role": { "value": "button" }, "name": { "value": "Submit" } }),
        json!({ "nodeId": "2", "backendDOMNodeId": 20, "role": { "value": "button" }, "name": { "value": "Submit Order" } }),
        json!({ "nodeId": "3", "backendDOMNodeId": 30, "role": { "value": "Button" }, "name": { "value": "Submit" } }),
    ];
    // Prefers exact match (30) over earlier substring match (20), skips ignored (10)
    let m_exact = match_anchor_in_ax_nodes(
        &ax_nodes,
        &SemanticAnchor {
            role: Some("button".into()),
            name: Some("Submit".into()),
            exact: false,
            nth: 0,
        },
    )
    .unwrap();
    assert_eq!(m_exact.backend_dom_node_id, 30);
    assert!(m_exact.exact_match);

    // Substring match when !exact
    let m_sub = match_anchor_in_ax_nodes(
        &ax_nodes,
        &SemanticAnchor {
            role: Some("BUTTON".into()),
            name: Some("order".into()),
            exact: false,
            nth: 0,
        },
    )
    .unwrap();
    assert_eq!(m_sub.backend_dom_node_id, 20);
    assert!(!m_sub.exact_match);

    // Exact=true rejects substring-only match
    assert!(match_anchor_in_ax_nodes(
        &ax_nodes,
        &SemanticAnchor {
            role: Some("button".into()),
            name: Some("order".into()),
            exact: true,
            nth: 0,
        },
    )
    .is_none());
}

#[test]
fn webmcp_scripts_and_declarative_schema_synthesis() {
    use crate::webmcp::{
        call_tool_script, discovery_script, synthesize_declarative_schema, DeclarativeField,
    };

    let disc = discovery_script();
    assert!(disc.contains("document.modelContext"));
    assert!(disc.contains("navigator.modelContext"));
    assert!(disc.contains("getTools"));
    assert!(disc.contains("listTools"));
    assert!(disc.contains("form[toolname]"));
    assert!(disc.contains("toolparamdescription"));

    let call = call_tool_script("search_items", &json!({ "query": "tent", "limit": 5 }));
    assert!(call.contains("\"search_items\""));
    assert!(call.contains("\"tent\""));
    assert!(call.contains("requestSubmit"));
    assert!(call.contains("callTool"));

    let schema = synthesize_declarative_schema(&[
        DeclarativeField {
            name: "query".into(),
            tag: "input".into(),
            input_type: "text".into(),
            required: true,
            description: Some("Search keywords".into()),
            options: vec![],
        },
        DeclarativeField {
            name: "maxPrice".into(),
            tag: "input".into(),
            input_type: "number".into(),
            required: false,
            description: None,
            options: vec![],
        },
        DeclarativeField {
            name: "inStock".into(),
            tag: "input".into(),
            input_type: "checkbox".into(),
            required: false,
            description: Some("Only in-stock".into()),
            options: vec![],
        },
        DeclarativeField {
            name: "category".into(),
            tag: "select".into(),
            input_type: "select".into(),
            required: true,
            description: None,
            options: vec!["camp".into(), "hike".into()],
        },
        DeclarativeField {
            name: "csrf".into(),
            tag: "input".into(),
            input_type: "hidden".into(),
            required: true,
            description: None,
            options: vec![],
        },
    ]);
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["query"]["type"], "string");
    assert_eq!(
        schema["properties"]["query"]["description"],
        "Search keywords"
    );
    assert_eq!(schema["properties"]["maxPrice"]["type"], "number");
    assert_eq!(schema["properties"]["inStock"]["type"], "boolean");
    assert_eq!(
        schema["properties"]["category"]["enum"],
        json!(["camp", "hike"])
    );
    assert!(schema["properties"].get("csrf").is_none());
    assert_eq!(schema["required"], json!(["query", "category"]));
}

#[tokio::test]
async fn fetch_md_http_mock_server_and_policy() {
    use crate::markdown::fetch_markdown;
    use crate::policy::Policy;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        for _ in 0..3 {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = [0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]);
            let first_line = req.lines().next().unwrap_or("");
            let has_md_accept = req.lines().any(|l| {
                l.to_ascii_lowercase().starts_with("accept:") && l.contains("text/markdown")
            });
            assert!(
                has_md_accept,
                "expected Accept: text/markdown header, got:\n{req}"
            );

            let resp = if first_line.contains("GET /doc ") {
                let body = "# Hello Markdown\n\nFast read works.";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/markdown; charset=utf-8\r\nX-Markdown-Tokens: 42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else if first_line.contains("GET /html ") {
                let body = "<html><body>Plain HTML</body></html>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let body = "0123456789ABCDEF";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/markdown\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            };
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });

    let pol = Policy::default();
    let md_res = fetch_markdown(&format!("http://{addr}/doc"), 5_000, 4096, &pol)
        .await
        .unwrap();
    assert_eq!(md_res["ok"], true);
    assert_eq!(md_res["status"], 200);
    assert_eq!(md_res["isMarkdown"], true);
    assert_eq!(md_res["markdownTokens"], 42);
    assert_eq!(md_res["truncated"], false);
    assert_eq!(md_res["content"], "# Hello Markdown\n\nFast read works.");

    let html_res = fetch_markdown(&format!("http://{addr}/html"), 5_000, 4096, &pol)
        .await
        .unwrap();
    assert_eq!(html_res["isMarkdown"], false);
    assert!(html_res["markdownTokens"].is_null());

    let trunc_res = fetch_markdown(&format!("http://{addr}/long"), 5_000, 6, &pol)
        .await
        .unwrap();
    assert_eq!(trunc_res["truncated"], true);
    assert_eq!(trunc_res["bytes"], 6);
    assert_eq!(trunc_res["content"], "012345");

    // Policy blocks before HTTP call
    let blocked_pol = Policy {
        blocked_domains: vec!["127.0.0.1".into()],
        ..Policy::default()
    };
    let err = fetch_markdown(&format!("http://{addr}/doc"), 5_000, 4096, &blocked_pol)
        .await
        .unwrap_err();
    assert_eq!(err.code, "policy_blocked");

    let _ = server.await;
}

#[test]
fn cli_parsing_for_all_new_commands() {
    // batch with --steps, --continue-on-error, --delay-ms
    let p_batch = parse_args(&[
        "batch".into(),
        "--steps".into(),
        r#"[{"cmd":"wait","ms":10}]"#.into(),
        "--continue-on-error".into(),
        "--delay-ms".into(),
        "50".into(),
    ])
    .unwrap();
    assert_eq!(p_batch.positional, vec!["batch"]);
    assert!(p_batch.flag_bool("continueOnError"));
    assert_eq!(p_batch.flag_str("delayMs"), Some("50"));
    assert!(p_batch.flag_str("steps").is_some());

    // batch with stdin `-`
    let p_batch_stdin = parse_args(&["batch".into(), "-".into()]).unwrap();
    assert_eq!(p_batch_stdin.positional, vec!["batch", "-"]);

    // recipe save & run with repeatable --var
    let p_save = parse_args(&[
        "recipe".into(),
        "save".into(),
        "checkout".into(),
        "--file".into(),
        "/tmp/steps.json".into(),
        "--description".into(),
        "Checkout flow".into(),
        "--url-pattern".into(),
        "https://shop.test/*".into(),
    ])
    .unwrap();
    assert_eq!(p_save.positional, vec!["recipe", "save", "checkout"]);
    assert_eq!(p_save.flag_str("file"), Some("/tmp/steps.json"));
    assert_eq!(p_save.flag_str("description"), Some("Checkout flow"));
    assert_eq!(p_save.flag_str("urlPattern"), Some("https://shop.test/*"));

    let p_run = parse_args(&[
        "recipe".into(),
        "run".into(),
        "checkout".into(),
        "--var".into(),
        "email=a@b.com".into(),
        "--var=sku=ABC".into(),
        "--strict".into(),
        "--continue-on-error".into(),
    ])
    .unwrap();
    assert_eq!(p_run.positional, vec!["recipe", "run", "checkout"]);
    assert_eq!(p_run.flag_str_list("var"), vec!["email=a@b.com", "sku=ABC"]);
    assert!(p_run.flag_bool("strict"));
    assert!(p_run.flag_bool("continueOnError"));

    // tools & call-tool
    let p_tools = parse_args(&["tools".into()]).unwrap();
    assert_eq!(p_tools.positional, vec!["tools"]);
    assert!(PAGE_COMMANDS.contains(&"tools"));

    let p_call = parse_args(&[
        "call-tool".into(),
        "search".into(),
        "--input".into(),
        r#"{"q":"gear"}"#.into(),
    ])
    .unwrap();
    assert_eq!(p_call.positional, vec!["call-tool", "search"]);
    assert_eq!(
        command_args("call-tool", &p_call.positional[1..]),
        json!({ "name": "search" })
    );
    assert_eq!(p_call.flag_str("input"), Some(r#"{"q":"gear"}"#));

    // fetch-md
    let p_md = parse_args(&[
        "fetch-md".into(),
        "https://example.com/docs".into(),
        "--timeout".into(),
        "8000".into(),
        "--max-bytes".into(),
        "32768".into(),
    ])
    .unwrap();
    assert_eq!(
        p_md.positional,
        vec!["fetch-md", "https://example.com/docs"]
    );
    assert_eq!(p_md.flag_str("timeout"), Some("8000"));
    assert_eq!(p_md.flag_str("maxBytes"), Some("32768"));

    // fill-secret
    let p_sec = parse_args(&[
        "fill-secret".into(),
        "@e3".into(),
        "MY_PASS".into(),
        "--clear".into(),
    ])
    .unwrap();
    assert_eq!(
        command_args("fill-secret", &p_sec.positional[1..]),
        json!({ "ref": "@e3", "secret": "MY_PASS" })
    );
    assert!(p_sec.flag_bool("clear"));

    // assert
    let p_assert = parse_args(&[
        "assert".into(),
        "--url-contains".into(),
        "/done".into(),
        "--url-regex".into(),
        "^https://".into(),
        "--title-contains".into(),
        "Success".into(),
        "--text-contains".into(),
        "Order placed".into(),
        "--text-absent".into(),
        "Error".into(),
        "--role".into(),
        "button".into(),
        "--name".into(),
        "Continue".into(),
        "--js".into(),
        "window.__ready === true".into(),
    ])
    .unwrap();
    assert_eq!(p_assert.positional, vec!["assert"]);
    assert_eq!(p_assert.flag_str("urlContains"), Some("/done"));
    assert_eq!(p_assert.flag_str("urlRegex"), Some("^https://"));
    assert_eq!(p_assert.flag_str("titleContains"), Some("Success"));
    assert_eq!(p_assert.flag_str("textContains"), Some("Order placed"));
    assert_eq!(p_assert.flag_str("textAbsent"), Some("Error"));
    assert_eq!(p_assert.flag_str("role"), Some("button"));
    assert_eq!(p_assert.flag_str("name"), Some("Continue"));
    assert_eq!(p_assert.flag_str("js"), Some("window.__ready === true"));
}

#[tokio::test]
async fn mock_cdp_batch_recipe_healing_assert_and_webmcp() {
    use crate::actions;
    use crate::cdp::CdpClient;
    use crate::daemon::Daemon;
    use crate::page_session::{PageSession, RefRegistry};
    use crate::snapshot::RefEntry;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::Arc;
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let inserted_texts = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let inserted_clone = inserted_texts.clone();

    let server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(txt) = msg else { continue };
            let req: serde_json::Value = serde_json::from_str(&txt).unwrap_or(json!({}));
            let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(json!({}));

            if method == "Input.insertText" {
                if let Some(t) = params.get("text").and_then(|v| v.as_str()) {
                    inserted_clone.lock().unwrap().push(t.to_string());
                }
            }

            let resp = match method {
                "Target.attachToTarget" => json!({ "id": id, "result": { "sessionId": "S1" } }),
                "Page.getFrameTree" => json!({
                    "id": id,
                    "result": { "frameTree": { "frame": { "id": "F1", "loaderId": "L1", "url": "https://shop.example.com/checkout" } } }
                }),
                "Runtime.evaluate" => {
                    let expr = params
                        .get("expression")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let val = if expr.contains("document.title") {
                        json!({ "title": "Checkout Done", "href": "https://shop.example.com/checkout" })
                    } else if expr.contains("document.body.innerText") {
                        json!("Order confirmed #1234")
                    } else if expr.contains("form[toolname]") && expr.contains("const seen") {
                        json!({
                            "url": "https://shop.example.com/checkout",
                            "tools": [{
                                "name": "apply_coupon",
                                "description": "Apply coupon code",
                                "source": "declarative",
                                "inputSchema": { "type": "object", "properties": { "code": { "type": "string" } }, "required": ["code"] }
                            }]
                        })
                    } else if expr.contains("apply_coupon") && expr.contains("requestSubmit") {
                        json!({
                            "ok": true,
                            "tool": "apply_coupon",
                            "source": "declarative",
                            "submitted": true,
                            "fieldsFilled": ["code"]
                        })
                    } else if expr == "1 + 1 === 2" {
                        json!(true)
                    } else if expr == "false" {
                        json!(false)
                    } else {
                        json!("complete")
                    };
                    json!({ "id": id, "result": { "result": { "value": val } } })
                }
                "DOM.resolveNode" => {
                    let bid = params
                        .get("backendNodeId")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    if bid == 101 || bid == 202 {
                        json!({ "id": id, "result": { "object": { "objectId": format!("obj-{bid}") } } })
                    } else {
                        json!({ "id": id, "error": { "code": -32000, "message": "No node with given id found" } })
                    }
                }
                "DOM.getContentQuads" => json!({
                    "id": id,
                    "result": { "quads": [[10.0, 10.0, 50.0, 10.0, 50.0, 30.0, 10.0, 30.0]] }
                }),
                "Accessibility.getFullAXTree" => json!({
                    "id": id,
                    "result": {
                        "nodes": [
                            { "nodeId": "1", "backendDOMNodeId": 101, "role": { "value": "button" }, "name": { "value": "Cached Button" } },
                            { "nodeId": "2", "backendDOMNodeId": 202, "role": { "value": "button" }, "name": { "value": "Submit Payment" } }
                        ]
                    }
                }),
                _ => json!({ "id": id, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let cdp = CdpClient::connect(&format!("ws://{addr}"), 5_000)
        .await
        .unwrap();
    let session = Arc::new(PageSession::new("T1".to_string(), cdp));
    session.ensure_attached().await.unwrap();
    let daemon = Daemon::new(format!("mbrowser-test-{}", P::uuid_v4())).unwrap();

    // Seed ref registry with a valid ref (e1 -> 101) and a stale ref (e99 -> 999)
    {
        let mut st = session.state.lock().unwrap();
        let lid = st.loader_id.clone();
        let mut refs = HashMap::new();
        refs.insert(
            "e1".to_string(),
            RefEntry {
                backend_dom_node_id: 101,
                frame_id: None,
                role: "button".into(),
                name: "Cached Button".into(),
                nth: 0,
            },
        );
        refs.insert(
            "e99".to_string(),
            RefEntry {
                backend_dom_node_id: 999,
                frame_id: None,
                role: "button".into(),
                name: "Old Submit".into(),
                nth: 0,
            },
        );
        st.registry = Some(RefRegistry {
            refs,
            loader_id: lid,
            stale: false,
        });
    }

    // 1. WebMCP tools discovery & call-tool
    let tools_res = actions::dispatch(&daemon, Some(&session), "test", "tools", &json!({}))
        .await
        .unwrap();
    assert_eq!(tools_res["ok"], true);
    assert_eq!(tools_res["count"], 1);
    assert_eq!(tools_res["tools"][0]["name"], "apply_coupon");

    let call_res = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "call-tool",
        &json!({ "name": "apply_coupon", "input": { "code": "SAVE20" } }),
    )
    .await
    .unwrap();
    assert_eq!(call_res["ok"], true);
    assert_eq!(call_res["source"], "declarative");
    assert_eq!(call_res["submitted"], true);
    assert_eq!(call_res["fieldsFilled"], json!(["code"]));

    // 2. Assert passing & failing
    let assert_ok = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "assert",
        &json!({
            "urlContains": "/checkout",
            "urlRegex": "^https://shop\\.example\\.com/",
            "titleContains": "Checkout",
            "textContains": "Order confirmed",
            "textAbsent": "Payment failed",
            "role": "button",
            "name": "Submit Payment",
            "js": "1 + 1 === 2"
        }),
    )
    .await
    .unwrap();
    assert_eq!(assert_ok["ok"], true);
    assert_eq!(assert_ok["passed"], true);
    assert_eq!(assert_ok["checks"].as_array().unwrap().len(), 7);

    let assert_fail = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "assert",
        &json!({ "textContains": "Missing Phrase", "js": "false" }),
    )
    .await
    .unwrap();
    assert_eq!(assert_fail["ok"], true);
    assert_eq!(assert_fail["passed"], false);

    // 3. Batch execution (stop on first error vs continueOnError)
    let batch_res = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "batch",
        &json!({
            "steps": [
                { "cmd": "wait", "ms": 1 },
                { "cmd": "assert", "urlContains": "/wrong-path" },
                { "cmd": "wait", "ms": 1 }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(batch_res["ok"], false);
    assert_eq!(batch_res["completed"], 1);
    assert_eq!(batch_res["total"], 3);
    assert_eq!(batch_res["stoppedEarly"], true);
    assert_eq!(batch_res["results"].as_array().unwrap().len(), 2);

    // 4. Recipe run: direct -> cacheHit -> healed -> needsReexplore
    let recipe_ok = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "recipe-run",
        &json!({
            "name": "checkout-test",
            "steps": [
                { "cmd": "wait", "ms": 1 },
                { "cmd": "hover", "target": "@e1" },
                { "cmd": "hover", "target": "@e99", "anchor": { "role": "button", "name": "Submit Payment" } }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(recipe_ok["ok"], true);
    assert_eq!(recipe_ok["needsReexplore"], false);
    assert_eq!(recipe_ok["results"][0]["resolution"], "direct");
    assert_eq!(recipe_ok["results"][1]["resolution"], "cacheHit");
    assert_eq!(recipe_ok["results"][2]["resolution"], "healed");

    let recipe_miss = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "recipe-run",
        &json!({
            "name": "checkout-miss",
            "steps": [
                { "cmd": "hover", "anchor": { "role": "button", "name": "Nonexistent CTA" } }
            ]
        }),
    )
    .await
    .unwrap();
    assert_eq!(recipe_miss["ok"], false);
    assert_eq!(recipe_miss["needsReexplore"], true);
    assert_eq!(recipe_miss["failedStep"], 0);

    // 5. Zero-context fill-secret end-to-end (injects secret via CDP, never leaks in output)
    let _env_guard = env_lock().lock().await;
    let tmp_vault = std::env::temp_dir().join(format!("mbrowser-e2e-vault-{}.json", P::uuid_v4()));
    fs::write(
        &tmp_vault,
        r#"[{"name":"CHECKOUT_PIN","value":"top-secret-9876"}]"#,
    )
    .unwrap();
    let prev_vault = std::env::var_os("MULTICC_SECRETS_FILE");
    let prev_policy = std::env::var_os("MBROWSER_POLICY_PATH");
    std::env::set_var("MULTICC_SECRETS_FILE", &tmp_vault);
    std::env::remove_var("MBROWSER_POLICY_PATH");
    let fill_res = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "CHECKOUT_PIN", "clear": false }),
    )
    .await;
    match prev_vault {
        Some(v) => std::env::set_var("MULTICC_SECRETS_FILE", v),
        None => std::env::remove_var("MULTICC_SECRETS_FILE"),
    }
    match prev_policy {
        Some(v) => std::env::set_var("MBROWSER_POLICY_PATH", v),
        None => std::env::remove_var("MBROWSER_POLICY_PATH"),
    }
    drop(_env_guard);
    let _ = fs::remove_file(&tmp_vault);
    let fill_val = fill_res.unwrap();
    assert_eq!(fill_val["ok"], true);
    assert_eq!(fill_val["secret"], "CHECKOUT_PIN");
    assert_eq!(fill_val["filled"], true);
    assert_eq!(fill_val["totp"], false);
    assert_eq!(fill_val["length"], 15);
    assert!(
        !fill_val.to_string().contains("top-secret-9876"),
        "secret value must never appear in response"
    );
    assert_eq!(
        inserted_texts.lock().unwrap().as_slice(),
        &["top-secret-9876".to_string()]
    );

    server.abort();
}

#[test]
fn totp_rfc6238_vectors_otpauth_parsing_and_error_redaction() {
    use crate::recipe::normalize_step;
    use crate::secrets::{decode_base32, generate_totp_at, is_otpauth_totp_uri};

    // RFC 6238 SHA-1 test key: ASCII "12345678901234567890"
    let rfc_seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    assert_eq!(
        decode_base32(rfc_seed).unwrap(),
        b"12345678901234567890".to_vec()
    );
    // Case-insensitive, whitespace, hyphens, and optional '=' padding
    assert_eq!(
        decode_base32("  gezd-gnbv gy3t\tqojq gezd-gnbv gy3t qojq====\n").unwrap(),
        b"12345678901234567890".to_vec()
    );

    // Official RFC 6238 Appendix B SHA-1 test vectors (6-digit default and 8-digit via otpauth URI)
    let otp_59_6 = generate_totp_at(rfc_seed, 59).unwrap();
    assert_eq!(otp_59_6.as_str(), "287082");
    assert_eq!(format!("{otp_59_6}"), "[REDACTED]");
    assert_eq!(format!("{otp_59_6:?}"), "[REDACTED]");
    assert!(!format!("{otp_59_6}").contains("287082"));
    assert!(!format!("{otp_59_6:?}").contains("287082"));

    let uri_8 = "otpauth://totp/Example:alice@example.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8&period=30";
    assert!(is_otpauth_totp_uri(uri_8));
    assert!(!is_otpauth_totp_uri(rfc_seed));
    assert!(!is_otpauth_totp_uri(
        "otpauth://hotp/Example?secret=GEZDGNBV"
    ));

    let otp_59_8 = generate_totp_at(uri_8, 59).unwrap();
    assert_eq!(otp_59_8.as_str(), "94287082");
    assert_eq!(format!("{otp_59_8}"), "[REDACTED]");

    let otp_1111111109_8 = generate_totp_at(uri_8, 1_111_111_109).unwrap();
    assert_eq!(otp_1111111109_8.as_str(), "07081804");

    let otp_1234567890_8 = generate_totp_at(uri_8, 1_234_567_890).unwrap();
    assert_eq!(otp_1234567890_8.as_str(), "89005924");

    // Explicit SHA1 algorithm and custom period work
    let uri_sha1 = "otpauth://totp/Acme:ops@acme.com?secret=gezd-gnbv-gy3t-qojq-gezd-gnbv-gy3t-qojq&algorithm=SHA1&digits=6&period=30";
    assert_eq!(generate_totp_at(uri_sha1, 59).unwrap().as_str(), "287082");

    // Error redaction: invalid Base32 never echoes the seed
    let bad_seed = "SUPERSECRETSEED!INVALID89";
    let err_b32 = generate_totp_at(bad_seed, 59).unwrap_err();
    assert_eq!(err_b32.code, "totp_error");
    assert!(!err_b32.message.contains("SUPERSECRETSEED"));
    assert!(!err_b32.message.contains("INVALID89"));
    assert!(!format!("{err_b32:?}").contains("SUPERSECRETSEED"));

    // Error redaction: unsupported algorithm never echoes URI or seed
    let bad_alg_uri = "otpauth://totp/Acme:bob@acme.com?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&algorithm=SHA256&digits=6";
    let err_alg = generate_totp_at(bad_alg_uri, 59).unwrap_err();
    assert_eq!(err_alg.code, "totp_error");
    assert!(!err_alg.message.contains("GEZDGNBV"));
    assert!(!err_alg.message.contains("otpauth://"));
    assert!(!err_alg.message.contains("bob@acme.com"));

    // Error redaction: hotp rejected, out-of-range digits/period rejected
    let hotp_uri = "otpauth://hotp/Acme:bob?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let err_hotp = generate_totp_at(hotp_uri, 59).unwrap_err();
    assert_eq!(err_hotp.code, "totp_error");
    assert!(!err_hotp.message.contains("GEZDGNBV"));

    let bad_digits = "otpauth://totp/Acme?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9";
    assert_eq!(
        generate_totp_at(bad_digits, 59).unwrap_err().code,
        "totp_error"
    );

    let bad_period = "otpauth://totp/Acme?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&period=0";
    assert_eq!(
        generate_totp_at(bad_period, 59).unwrap_err().code,
        "totp_error"
    );

    // CLI parsing & USAGE & recipe step normalization for --totp
    assert!(USAGE.contains("fill-secret REF SECRET_NAME [--clear] [--totp]"));
    let parsed_totp = parse_args(&[
        "fill-secret".into(),
        "@e3".into(),
        "MY_2FA".into(),
        "--clear".into(),
        "--totp".into(),
    ])
    .unwrap();
    assert!(parsed_totp.flag_bool("totp"));
    assert!(parsed_totp.flag_bool("clear"));

    let norm = normalize_step(&json!({
        "cmd": "fill-secret",
        "target": "@e3",
        "secret": "MY_2FA",
        "totp": true,
        "clear": true
    }))
    .unwrap();
    assert_eq!(norm.cmd, "fill-secret");
    assert_eq!(norm.args["ref"], "@e3");
    assert_eq!(norm.args["secret"], "MY_2FA");
    assert_eq!(norm.args["totp"], true);
    assert_eq!(norm.args["clear"], true);

    let bad_step = normalize_step(&json!({
        "cmd": "fill-secret",
        "target": "@e3",
        "secret": "MY_2FA",
        "totp": "yes"
    }));
    assert_eq!(bad_step.unwrap_err().code, "usage");
}

#[tokio::test]
async fn mock_cdp_fill_secret_totp_security_and_policy_ordering() {
    use crate::actions;
    use crate::cdp::CdpClient;
    use crate::daemon::Daemon;
    use crate::page_session::{PageSession, RefRegistry};
    use crate::secrets::generate_totp_at;
    use crate::snapshot::RefEntry;
    use futures_util::{SinkExt, StreamExt};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    let _env_guard = env_lock().lock().await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let current_url = Arc::new(Mutex::new(
        "https://auth.trusted.example.com/2fa".to_string(),
    ));
    let fail_insert = Arc::new(Mutex::new(false));
    let inserted_texts = Arc::new(Mutex::new(Vec::<String>::new()));

    let url_clone = current_url.clone();
    let fail_clone = fail_insert.clone();
    let inserted_clone = inserted_texts.clone();

    let server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(txt) = msg else { continue };
            let req: serde_json::Value = serde_json::from_str(&txt).unwrap_or(json!({}));
            let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(json!({}));

            let resp = match method {
                "Target.attachToTarget" => json!({ "id": id, "result": { "sessionId": "S-TOTP" } }),
                "Page.getFrameTree" => {
                    let href = url_clone.lock().unwrap().clone();
                    json!({
                        "id": id,
                        "result": { "frameTree": { "frame": { "id": "F1", "loaderId": "L1", "url": href } } }
                    })
                }
                "Runtime.evaluate" => {
                    let href = url_clone.lock().unwrap().clone();
                    json!({
                        "id": id,
                        "result": { "result": { "value": { "title": "2FA Verify", "href": href } } }
                    })
                }
                "DOM.resolveNode" => json!({
                    "id": id,
                    "result": { "object": { "objectId": "obj-otp-input" } }
                }),
                "Input.insertText" => {
                    if *fail_clone.lock().unwrap() {
                        json!({
                            "id": id,
                            "error": { "code": -32000, "message": "CDP insertText failed" }
                        })
                    } else {
                        if let Some(t) = params.get("text").and_then(|v| v.as_str()) {
                            inserted_clone.lock().unwrap().push(t.to_string());
                        }
                        json!({ "id": id, "result": {} })
                    }
                }
                _ => json!({ "id": id, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let cdp = CdpClient::connect(&format!("ws://{addr}"), 5_000)
        .await
        .unwrap();
    let session = Arc::new(PageSession::new("T-TOTP".to_string(), cdp));
    session.ensure_attached().await.unwrap();
    let daemon = Daemon::new(format!("mbrowser-totp-test-{}", P::uuid_v4())).unwrap();

    // Seed ref @e1 -> backendDOMNodeId 501
    {
        let mut st = session.state.lock().unwrap();
        let lid = st.loader_id.clone();
        let mut refs = HashMap::new();
        refs.insert(
            "e1".to_string(),
            RefEntry {
                backend_dom_node_id: 501,
                frame_id: None,
                role: "textbox".into(),
                name: "Authenticator Code".into(),
                nth: 0,
            },
        );
        st.registry = Some(RefRegistry {
            refs,
            loader_id: lid,
            stale: false,
        });
    }

    let tmp_dir = std::env::temp_dir().join(format!("mbrowser-totp-e2e-{}", P::uuid_v4()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let vault_file = tmp_dir.join("secrets.json");
    let policy_file = tmp_dir.join("browser-policy.json");

    let seed = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
    let uri = format!("otpauth://totp/Example:alice@example.com?secret={seed}&digits=6&period=30");
    let bad_seed = "INVALID!BASE32!CANARY99";

    fs::write(
        &vault_file,
        serde_json::to_string(&json!([
            { "name": "MY_2FA", "value": seed },
            { "name": "MY_2FA_URI", "value": uri },
            { "name": "MY_BAD_2FA", "value": bad_seed }
        ]))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        &policy_file,
        serde_json::to_string(&json!({
            "allowSecretFillDomains": ["auth.trusted.example.com"]
        }))
        .unwrap(),
    )
    .unwrap();

    let prev_vault = std::env::var_os("MULTICC_SECRETS_FILE");
    let prev_policy = std::env::var_os("MBROWSER_POLICY_PATH");
    std::env::set_var("MULTICC_SECRETS_FILE", &vault_file);
    std::env::set_var("MBROWSER_POLICY_PATH", &policy_file);

    // (a) Explicit --totp on trusted domain
    let t_before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let res = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "MY_2FA", "clear": true, "totp": true }),
    )
    .await
    .unwrap();
    let t_after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let expected_before = generate_totp_at(seed, t_before).unwrap();
    let expected_after = generate_totp_at(seed, t_after).unwrap();
    let inserted_code = {
        let log = inserted_texts.lock().unwrap();
        assert_eq!(log.len(), 1);
        log[0].clone()
    };
    assert_eq!(inserted_code.len(), 6);
    assert!(inserted_code.chars().all(|c| c.is_ascii_digit()));
    assert!(
        inserted_code == expected_before.as_str() || inserted_code == expected_after.as_str(),
        "CDP Input.insertText must receive exact 6-digit RFC 6238 TOTP code"
    );

    assert_eq!(res["ok"], true);
    assert_eq!(res["ref"], "@e1");
    assert_eq!(res["secret"], "MY_2FA");
    assert_eq!(res["filled"], true);
    assert_eq!(res["totp"], true);
    assert_eq!(res["length"], 6);

    let res_json = res.to_string();
    let res_dbg = format!("{res:?}");
    assert!(!res_json.contains(seed));
    assert!(!res_json.contains(&inserted_code));
    assert!(!res_dbg.contains(seed));
    assert!(!res_dbg.contains(&inserted_code));

    // (b) Auto-detected otpauth://totp/... URI (even without explicit totp flag)
    let t_uri_before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let res_uri = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "MY_2FA_URI", "clear": false }),
    )
    .await
    .unwrap();
    let t_uri_after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let exp_uri_a = generate_totp_at(&uri, t_uri_before).unwrap();
    let exp_uri_b = generate_totp_at(&uri, t_uri_after).unwrap();
    let uri_inserted = {
        let log = inserted_texts.lock().unwrap();
        assert_eq!(log.len(), 2);
        log[1].clone()
    };
    assert!(uri_inserted == exp_uri_a.as_str() || uri_inserted == exp_uri_b.as_str());
    assert_eq!(res_uri["totp"], true);
    assert_eq!(res_uri["length"], 6);
    assert!(!res_uri.to_string().contains(seed));
    assert!(!res_uri.to_string().contains(&uri_inserted));
    assert!(!res_uri.to_string().contains("otpauth://"));

    // (c) Error paths never leak seed or OTP code
    let bad_err = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "MY_BAD_2FA", "totp": true }),
    )
    .await
    .unwrap_err();
    assert_eq!(bad_err.code, "totp_error");
    assert!(!bad_err.message.contains("CANARY99"));
    assert!(!format!("{bad_err:?}").contains("CANARY99"));

    *fail_insert.lock().unwrap() = true;
    let cdp_err = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "MY_2FA", "totp": true }),
    )
    .await
    .unwrap_err();
    *fail_insert.lock().unwrap() = false;
    assert!(!cdp_err.message.contains(seed));
    assert!(!cdp_err.message.contains(&inserted_code));
    assert!(!format!("{cdp_err:?}").contains(seed));
    assert!(!format!("{cdp_err:?}").contains(&inserted_code));

    // (d) Policy blocks untrusted domain BEFORE vault is ever read!
    *current_url.lock().unwrap() = "https://phishing.untrusted.example.com/2fa".to_string();
    // Point vault to a missing file: if vault were read before policy, error would be `secret_not_found`
    let nonexistent_vault = tmp_dir.join("definitely-missing-vault.json");
    std::env::set_var("MULTICC_SECRETS_FILE", &nonexistent_vault);
    let count_before = inserted_texts.lock().unwrap().len();
    let policy_err = actions::dispatch(
        &daemon,
        Some(&session),
        "test",
        "fill-secret",
        &json!({ "ref": "@e1", "secret": "MY_2FA", "totp": true }),
    )
    .await
    .unwrap_err();
    assert_eq!(
        policy_err.code, "policy_blocked",
        "allowSecretFillDomains must block untrusted domains BEFORE touching the secrets vault"
    );
    assert_eq!(inserted_texts.lock().unwrap().len(), count_before);

    // Restore env vars & cleanup
    match prev_vault {
        Some(v) => std::env::set_var("MULTICC_SECRETS_FILE", v),
        None => std::env::remove_var("MULTICC_SECRETS_FILE"),
    }
    match prev_policy {
        Some(v) => std::env::set_var("MBROWSER_POLICY_PATH", v),
        None => std::env::remove_var("MBROWSER_POLICY_PATH"),
    }
    let _ = fs::remove_dir_all(&tmp_dir);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn test_p0_1_seller_order_export_replay_and_benchmark() {
    use crate::actions;
    use crate::cdp::CdpClient;
    use crate::client;
    use crate::daemon::Daemon;
    use crate::page_session::{PageSession, RefRegistry};
    use crate::recipe::{self, Recipe};
    use crate::snapshot::RefEntry;
    use futures_util::{SinkExt, StreamExt};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{TcpListener, UnixListener};
    use tokio_tungstenite::tungstenite::Message;

    let _env_guard = env_lock().lock().await;
    let prev_policy = std::env::var_os("MBROWSER_POLICY_PATH");
    std::env::remove_var("MBROWSER_POLICY_PATH");

    // 1. Load & validate shipped example recipe directly from disk
    let recipe_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/mbrowser-recipes/seller-order-export.json");
    let raw_recipe = fs::read_to_string(&recipe_path).unwrap_or_else(|e| {
        panic!(
            "failed to read shipped recipe {}: {e}",
            recipe_path.display()
        )
    });
    let recipe_doc: Recipe =
        serde_json::from_str(&raw_recipe).expect("shipped recipe must match Recipe JSON schema");
    assert_eq!(recipe_doc.name, "seller-order-export");
    assert_eq!(recipe_doc.steps.len(), 7);

    // Validate exact CLI command: `mbrowser recipe save seller-order-export --file <shipped-file>`
    let tmp_dir = std::env::temp_dir().join(format!("mbrowser-p01-bench-{}", P::uuid_v4()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let prev_recipes_dir = std::env::var_os("MBROWSER_RECIPES_DIR");
    std::env::set_var("MBROWSER_RECIPES_DIR", &tmp_dir);
    let save_exit = crate::cli::run_cli(&[
        "recipe".to_string(),
        "save".to_string(),
        "seller-order-export".to_string(),
        "--file".to_string(),
        recipe_path.to_string_lossy().into_owned(),
        "--json".to_string(),
    ])
    .await;
    match prev_recipes_dir {
        Some(v) => std::env::set_var("MBROWSER_RECIPES_DIR", v),
        None => std::env::remove_var("MBROWSER_RECIPES_DIR"),
    }
    assert_eq!(
        save_exit, 0,
        "mbrowser recipe save seller-order-export --file must succeed"
    );
    let reloaded = recipe::load_recipe_in(&tmp_dir, "seller-order-export").unwrap();
    assert_eq!(reloaded.steps.len(), 7);
    assert_eq!(reloaded.description, recipe_doc.description);
    assert_eq!(reloaded.url_pattern, recipe_doc.url_pattern);

    let vars = recipe::parse_var_assignments(&[
        "shop_id=shop-us-001".to_string(),
        "date_range=2026-04-01..2026-04-30".to_string(),
        "status=shipped".to_string(),
    ])
    .unwrap();
    let substituted_steps: Vec<serde_json::Value> = reloaded
        .steps
        .iter()
        .map(|s| recipe::substitute_vars(s, &vars, true).unwrap())
        .collect();

    // 2. Build realistic 120-node seller-backend AX tree state
    #[derive(Default)]
    struct PortalState {
        url: String,
        date_range: String,
        status: String,
        filters_applied: bool,
        modal_open: bool,
        export_queued: bool,
        ax_fetches: usize,
    }

    fn build_seller_ax_nodes(export_queued: bool) -> Vec<serde_json::Value> {
        let mut children: Vec<serde_json::Value> = Vec::with_capacity(121);
        let mut child_ids: Vec<String> = Vec::with_capacity(121);
        let mut nid = 1usize;

        let mut push_node = |bid: Option<i64>, role: &str, label: String| {
            let id_str = nid.to_string();
            let backend_id = bid.unwrap_or(1100 + nid as i64);
            child_ids.push(id_str.clone());
            children.push(json!({
                "nodeId": id_str,
                "parentId": "0",
                "backendDOMNodeId": backend_id,
                "role": { "value": role },
                "name": { "value": label }
            }));
            nid += 1;
        };

        // 12 sidebar navigation links
        for label in [
            "Dashboard",
            "Orders",
            "Products",
            "Inventory",
            "Shipments",
            "Returns",
            "Ads & Promotions",
            "Analytics",
            "Finance & Payouts",
            "Customer Messages",
            "Store Settings",
            "API & Webhooks",
        ] {
            push_node(None, "link", label.to_string());
        }

        // 7 topbar controls
        for (role, label) in [
            ("searchbox", "Search Orders by ID or Buyer"),
            ("button", "Notifications (4 unread)"),
            ("button", "Help Center"),
            ("combobox", "Active Store: US Flagship (shop-us-001)"),
            ("button", "Account Menu"),
            ("link", "Sync Status: Healthy"),
            ("button", "Bulk Print Labels"),
        ] {
            push_node(None, role, label.to_string());
        }

        // 5 core workflow interactive elements (backendDOMNodeIds 2001..=2005)
        for (bid, role, label) in [
            (2001i64, "textbox", "Order Date Range"),
            (2002i64, "combobox", "Order Status"),
            (2003i64, "button", "Apply Filters"),
            (2004i64, "button", "Export Orders CSV"),
            (2005i64, "button", "Confirm Export"),
        ] {
            push_node(Some(bid), role, label.to_string());
        }

        // 95 realistic order-table rows (19 orders x 5 AX nodes each = 95; + 1 RootWebArea + 12 + 7 + 5 = 120 nodes)
        for row in 1..=19 {
            let order_id = format!("ORD-2026-{:04}", 1000 + row);
            let buyer = format!("Customer #{row:02} (California, US)");
            let sku_line = format!(
                "SKU-GP-{:03} x{} — ${:.2}",
                100 + row,
                (row % 3) + 1,
                29.99 * ((row % 4) + 1) as f64
            );
            let status_txt = if row % 2 == 0 {
                "Shipped"
            } else {
                "Processing"
            };
            for (role, label) in [
                ("link", order_id),
                ("cell", buyer),
                ("cell", sku_line),
                ("cell", status_txt.to_string()),
                (
                    "button",
                    format!("View Order Details ORD-2026-{:04}", 1000 + row),
                ),
            ] {
                push_node(None, role, label);
            }
        }

        if export_queued {
            push_node(Some(2099), "status", "Export queued".to_string());
        }

        let mut nodes = Vec::with_capacity(children.len() + 1);
        nodes.push(json!({
            "nodeId": "0",
            "backendDOMNodeId": 1000,
            "role": { "value": "RootWebArea" },
            "name": { "value": "Seller Portal — Orders" },
            "childIds": child_ids
        }));
        nodes.extend(children);
        if !export_queued {
            assert_eq!(nodes.len(), 120);
        }
        nodes
    }

    let portal = Arc::new(Mutex::new(PortalState {
        url: "https://seller.example.com/dashboard".to_string(),
        ..Default::default()
    }));
    let portal_srv = portal.clone();

    // 3. Start loopback mock CDP WebSocket server
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let cdp_server = tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = tokio_tungstenite::accept_async(stream).await else {
            return;
        };
        while let Some(Ok(msg)) = ws.next().await {
            let Message::Text(txt) = msg else { continue };
            let req: serde_json::Value = serde_json::from_str(&txt).unwrap_or(json!({}));
            let id = req.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
            let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
            let params = req.get("params").cloned().unwrap_or(json!({}));

            let resp = match method {
                "Target.attachToTarget" => {
                    json!({ "id": id, "result": { "sessionId": "S-SELLER" } })
                }
                "Page.navigate" => {
                    if let Some(u) = params.get("url").and_then(|v| v.as_str()) {
                        let mut st = portal_srv.lock().unwrap();
                        st.url = u.to_string();
                        st.filters_applied = false;
                        st.modal_open = false;
                        st.export_queued = false;
                    }
                    json!({ "id": id, "result": { "frameId": "F1", "loaderId": "L1" } })
                }
                "Page.getFrameTree" => {
                    let href = portal_srv.lock().unwrap().url.clone();
                    json!({
                        "id": id,
                        "result": { "frameTree": { "frame": { "id": "F1", "loaderId": "L1", "url": href } } }
                    })
                }
                "Accessibility.getFullAXTree" => {
                    // Realistic 5ms AX serialization cost for a 120-node seller portal page
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    let queued = {
                        let mut st = portal_srv.lock().unwrap();
                        st.ax_fetches += 1;
                        st.export_queued
                    };
                    json!({
                        "id": id,
                        "result": { "nodes": build_seller_ax_nodes(queued) }
                    })
                }
                "DOM.resolveNode" => {
                    let bid = params
                        .get("backendNodeId")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    if (1000..=2999).contains(&bid) {
                        json!({
                            "id": id,
                            "result": { "object": { "objectId": format!("obj-{bid}") } }
                        })
                    } else {
                        json!({
                            "id": id,
                            "error": { "code": -32000, "message": "No node with given id found" }
                        })
                    }
                }
                "DOM.getContentQuads" => {
                    let bid = params
                        .get("backendNodeId")
                        .and_then(|v| v.as_i64())
                        .unwrap_or(0);
                    let (cx, cy) = match bid {
                        2003 => (300.0, 120.0), // Apply Filters
                        2004 => (500.0, 120.0), // Export Orders CSV
                        2005 => (700.0, 420.0), // Confirm Export
                        _ => (100.0, 100.0),
                    };
                    json!({
                        "id": id,
                        "result": {
                            "quads": [[
                                cx - 20.0, cy - 10.0,
                                cx + 20.0, cy - 10.0,
                                cx + 20.0, cy + 10.0,
                                cx - 20.0, cy + 10.0
                            ]]
                        }
                    })
                }
                "Input.insertText" => {
                    if let Some(t) = params.get("text").and_then(|v| v.as_str()) {
                        portal_srv.lock().unwrap().date_range = t.to_string();
                    }
                    json!({ "id": id, "result": {} })
                }
                "Input.dispatchMouseEvent" => {
                    if params.get("type").and_then(|v| v.as_str()) == Some("mouseReleased") {
                        let x = params.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let y = params.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                        let mut st = portal_srv.lock().unwrap();
                        if (x - 300.0).abs() < 1.0 && (y - 120.0).abs() < 1.0 {
                            st.filters_applied = true;
                        } else if (x - 500.0).abs() < 1.0 && (y - 120.0).abs() < 1.0 {
                            st.modal_open = true;
                        } else if (x - 700.0).abs() < 1.0 && (y - 420.0).abs() < 1.0 {
                            st.export_queued = true;
                        }
                    }
                    json!({ "id": id, "result": {} })
                }
                "Runtime.callFunctionOn" => {
                    let fn_decl = params
                        .get("functionDeclaration")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let val = if fn_decl.contains("isContentEditable") {
                        json!(false)
                    } else if fn_decl.contains("tag !== 'SELECT'") {
                        let wanted = params
                            .get("arguments")
                            .and_then(|a| a.as_array())
                            .and_then(|a| a.first())
                            .and_then(|o| o.get("value"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        portal_srv.lock().unwrap().status = wanted.to_string();
                        json!({ "ok": true, "value": wanted, "text": "Shipped" })
                    } else {
                        json!(null)
                    };
                    json!({ "id": id, "result": { "result": { "value": val } } })
                }
                "Runtime.evaluate" => {
                    let expr = params
                        .get("expression")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let st = portal_srv.lock().unwrap();
                    let val = if expr.contains("document.title") {
                        json!({ "title": "Seller Portal — Orders", "href": st.url })
                    } else if expr.contains("document.body.innerText") {
                        if st.export_queued {
                            json!(format!(
                                "Seller Portal — Orders ({}) | Export queued: seller_orders_{}.csv",
                                st.status, st.date_range
                            ))
                        } else {
                            json!("Seller Portal — Orders | 19 orders loaded")
                        }
                    } else {
                        json!("complete")
                    };
                    json!({ "id": id, "result": { "result": { "value": val } } })
                }
                _ => json!({ "id": id, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });

    let cdp = CdpClient::connect(&format!("ws://{addr}"), 5_000)
        .await
        .unwrap();
    let session = Arc::new(PageSession::new("T-BENCH".to_string(), cdp));
    session.ensure_attached().await.unwrap();
    let daemon = Daemon::new(format!("mbrowser-bench-{}", P::uuid_v4())).unwrap();

    // 4. Real Unix domain socket daemon IPC harness (2ms realistic per-CLI-invocation dispatch overhead)
    // Use /tmp short path to stay well under macOS SUN_LEN (104 bytes)
    let short_id = &P::uuid_v4()[..8];
    let sock_path = PathBuf::from(format!("/tmp/mb-p01-{short_id}.sock"));
    let _ = fs::remove_file(&sock_path);
    let unix_listener = UnixListener::bind(&sock_path).unwrap();
    let ipc_daemon = daemon.clone();
    let ipc_session = session.clone();
    let ipc_server = tokio::spawn(async move {
        while let Ok((stream, _)) = unix_listener.accept().await {
            let d = ipc_daemon.clone();
            let s = ipc_session.clone();
            tokio::spawn(async move {
                let (r, mut w) = stream.into_split();
                let mut reader = BufReader::new(r);
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                    return;
                }
                // Realistic 2ms CLI-to-daemon IPC transport/startup floor per turn
                tokio::time::sleep(Duration::from_millis(2)).await;
                let req: serde_json::Value = serde_json::from_str(line.trim()).unwrap_or(json!({}));
                let cmd = req.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
                let args = req.get("args").cloned().unwrap_or(json!({}));
                let resp = match actions::dispatch(&d, Some(&s), "bench", cmd, &args).await {
                    Ok(val) => json!({ "ok": true, "result": val }),
                    Err(e) => json!({ "ok": false, "code": e.code, "message": e.message }),
                };
                let mut out = resp.to_string();
                out.push('\n');
                let _ = w.write_all(out.as_bytes()).await;
            });
        }
    });

    // Helper to send a single daemon IPC turn and return (result, payload_bytes)
    async fn ipc_turn(
        sock: &std::path::Path,
        cmd: &str,
        args: serde_json::Value,
    ) -> (serde_json::Value, usize) {
        let payload = json!({ "cmd": cmd, "args": args });
        let resp = client::request_once(sock, &payload, 30_000).await.unwrap();
        let bytes = resp.to_string().len();
        let unwrapped = client::unwrap_response(resp).unwrap();
        (unwrapped, bytes)
    }

    // Helper to find `@eN` ref by label in rendered snapshot text (formatted as `role "Name" [eN]`)
    fn find_ref_in_snapshot(snap_text: &str, label: &str) -> String {
        for line in snap_text.lines() {
            if line.contains(label) {
                if let Some(start) = line.find("[e") {
                    let rest = &line[start + 1..];
                    if let Some(end) = rest.find(']') {
                        return format!("@{}", &rest[..end]);
                    }
                }
            }
        }
        panic!("label `{label}` not found in snapshot:\n{snap_text}");
    }

    // ===== PATH A: Traditional step-by-step interactive loop (12 IPC turns) =====
    let t_a_start = Instant::now();
    let mut path_a_bytes = 0usize;
    let mut path_a_turns = 0usize;

    let (_, b) = ipc_turn(
        &sock_path,
        "open",
        json!({ "url": "https://seller.example.com/orders?shop=shop-us-001" }),
    )
    .await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 1. snapshot -> type Order Date Range
    let (snap1, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    let date_ref = find_ref_in_snapshot(snap1["text"].as_str().unwrap(), "Order Date Range");
    let (_, b) = ipc_turn(
        &sock_path,
        "type",
        json!({ "ref": date_ref, "text": "2026-04-01..2026-04-30", "clear": true }),
    )
    .await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 2. snapshot -> select Order Status
    let (snap2, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    let status_ref = find_ref_in_snapshot(snap2["text"].as_str().unwrap(), "Order Status");
    let (_, b) = ipc_turn(
        &sock_path,
        "select",
        json!({ "ref": status_ref, "value": "shipped" }),
    )
    .await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 3. snapshot -> click Apply Filters
    let (snap3, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    let apply_ref = find_ref_in_snapshot(snap3["text"].as_str().unwrap(), "Apply Filters");
    let (_, b) = ipc_turn(&sock_path, "click", json!({ "ref": apply_ref })).await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 4. snapshot -> click Export Orders CSV
    let (snap4, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    let export_ref = find_ref_in_snapshot(snap4["text"].as_str().unwrap(), "Export Orders CSV");
    let (_, b) = ipc_turn(&sock_path, "click", json!({ "ref": export_ref })).await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 5. snapshot -> click Confirm Export
    let (snap5, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    let confirm_ref = find_ref_in_snapshot(snap5["text"].as_str().unwrap(), "Confirm Export");
    let (_, b) = ipc_turn(&sock_path, "click", json!({ "ref": confirm_ref })).await;
    path_a_bytes += b;
    path_a_turns += 1;

    // 6. final snapshot to verify completion
    let (snap6, b) = ipc_turn(&sock_path, "snapshot", json!({})).await;
    path_a_bytes += b;
    path_a_turns += 1;
    assert!(
        snap6["text"].as_str().unwrap().contains("Export queued"),
        "Path A final snapshot must confirm Export queued"
    );
    let path_a_ms = t_a_start.elapsed().as_secs_f64() * 1000.0;
    let path_a_tokens = path_a_bytes / 4;
    assert_eq!(path_a_turns, 12);

    // ===== PATH B (Run 1): ECR `recipe run` cold/healed on stale ref IDs (1 IPC turn) =====
    // Seed stale refs e1..e5 -> 9001..9005 (changed DOM IDs so every interactive step must self-heal!)
    {
        let mut st = session.state.lock().unwrap();
        let lid = st.loader_id.clone();
        let mut stale_refs = HashMap::new();
        for (idx, (role, name)) in [
            ("textbox", "Order Date Range"),
            ("combobox", "Order Status"),
            ("button", "Apply Filters"),
            ("button", "Export Orders CSV"),
            ("button", "Confirm Export"),
        ]
        .iter()
        .enumerate()
        {
            stale_refs.insert(
                format!("e{}", idx + 1),
                RefEntry {
                    backend_dom_node_id: 9001 + idx as i64,
                    frame_id: None,
                    role: (*role).to_string(),
                    name: (*name).to_string(),
                    nth: 0,
                },
            );
        }
        st.registry = Some(RefRegistry {
            refs: stale_refs,
            loader_id: lid,
            stale: false,
        });
    }

    let ax_before_cold = portal.lock().unwrap().ax_fetches;
    let t_b1_start = Instant::now();
    let (cold_res, path_b_cold_bytes) = ipc_turn(
        &sock_path,
        "recipe-run",
        json!({
            "name": "seller-order-export",
            "steps": substituted_steps,
            "continueOnError": false,
            "strict": true
        }),
    )
    .await;
    let path_b_cold_ms = t_b1_start.elapsed().as_secs_f64() * 1000.0;
    let path_b_cold_turns = 1usize;
    let path_b_cold_tokens = path_b_cold_bytes / 4;
    let ax_cold = portal.lock().unwrap().ax_fetches - ax_before_cold;

    assert_eq!(cold_res["ok"], true);
    assert_eq!(cold_res["completed"], 7);
    assert_eq!(cold_res["total"], 7);
    assert_eq!(cold_res["needsReexplore"], false);
    assert_eq!(cold_res["results"][0]["resolution"], "direct");
    for idx in 1..=5 {
        assert_eq!(
            cold_res["results"][idx]["resolution"], "healed",
            "Run 1 step {idx} should self-heal via semantic anchor"
        );
    }
    assert_eq!(cold_res["results"][6]["resolution"], "direct");
    assert_eq!(cold_res["results"][6]["result"]["passed"], true);

    // ===== PATH B (Run 2): ECR `recipe run` warm `cacheHit` replay (1 IPC turn) =====
    let ax_before_warm = portal.lock().unwrap().ax_fetches;
    let t_b2_start = Instant::now();
    let (warm_res, path_b_warm_bytes) = ipc_turn(
        &sock_path,
        "recipe-run",
        json!({
            "name": "seller-order-export",
            "steps": substituted_steps,
            "continueOnError": false,
            "strict": true
        }),
    )
    .await;
    let path_b_warm_ms = t_b2_start.elapsed().as_secs_f64() * 1000.0;
    let path_b_warm_turns = 1usize;
    let path_b_warm_tokens = path_b_warm_bytes / 4;
    let ax_warm = portal.lock().unwrap().ax_fetches - ax_before_warm;

    assert_eq!(warm_res["ok"], true);
    assert_eq!(warm_res["completed"], 7);
    assert_eq!(warm_res["total"], 7);
    assert_eq!(warm_res["needsReexplore"], false);
    assert_eq!(warm_res["results"][0]["resolution"], "direct");
    for idx in 1..=5 {
        assert_eq!(
            warm_res["results"][idx]["resolution"], "cacheHit",
            "Run 2 step {idx} should resolve via warm cacheHit"
        );
    }
    assert_eq!(warm_res["results"][6]["resolution"], "direct");
    assert_eq!(warm_res["results"][6]["result"]["passed"], true);
    assert_eq!(
        ax_warm, 1,
        "Warm cacheHit replay should skip all 5 interactive AX tree fetches (only 1 for final assert)"
    );

    let cold_token_reduction_pct =
        (1.0 - (path_b_cold_tokens as f64 / path_a_tokens as f64)) * 100.0;
    let warm_token_reduction_pct =
        (1.0 - (path_b_warm_tokens as f64 / path_a_tokens as f64)) * 100.0;
    let cold_speedup = path_a_ms / path_b_cold_ms;
    let warm_speedup = path_a_ms / path_b_warm_ms;

    println!(
        "[P0-1 BENCHMARK] PathA(interactive 12-turn): {path_a_ms:.1}ms | turns={path_a_turns} | bytes={path_a_bytes} | est_tokens={path_a_tokens} | ax_fetches=6"
    );
    println!(
        "[P0-1 BENCHMARK] PathB-Run1(recipe cold/healed): {path_b_cold_ms:.1}ms ({cold_speedup:.2}x) | turns={path_b_cold_turns} | bytes={path_b_cold_bytes} | est_tokens={path_b_cold_tokens} | token_reduction={cold_token_reduction_pct:.1}% | ax_fetches={ax_cold} | healed=5/5"
    );
    println!(
        "[P0-1 BENCHMARK] PathB-Run2(recipe warm/cacheHit): {path_b_warm_ms:.1}ms ({warm_speedup:.2}x) | turns={path_b_warm_turns} | bytes={path_b_warm_bytes} | est_tokens={path_b_warm_tokens} | token_reduction={warm_token_reduction_pct:.1}% | ax_fetches={ax_warm} | cacheHit=5/5"
    );

    assert!(
        cold_token_reduction_pct >= 70.0,
        "expected >= 70% token reduction on cold recipe replay, got {cold_token_reduction_pct:.1}%"
    );
    assert!(
        warm_token_reduction_pct >= 70.0,
        "expected >= 70% token reduction on warm recipe replay, got {warm_token_reduction_pct:.1}%"
    );
    assert!(path_b_warm_turns < path_a_turns);
    assert!(
        path_b_warm_ms < path_a_ms,
        "expected warm cacheHit replay ({path_b_warm_ms:.1}ms) to be faster than 12-turn interactive loop ({path_a_ms:.1}ms)"
    );

    // Cleanup
    match prev_policy {
        Some(v) => std::env::set_var("MBROWSER_POLICY_PATH", v),
        None => std::env::remove_var("MBROWSER_POLICY_PATH"),
    }
    ipc_server.abort();
    cdp_server.abort();
    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_dir_all(&tmp_dir);
}
