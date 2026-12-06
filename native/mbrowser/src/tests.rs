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
