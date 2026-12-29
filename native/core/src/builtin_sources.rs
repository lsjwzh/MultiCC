use crate::{account_subscription, cli_catalog_host, official_accounts, provider_store};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Source {
    pub id: String,
    pub name: String,
    pub models: Vec<String>,
    pub key: String,
    pub base: String,
    pub wire: String,
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= 16 * 1024 * 1024)
}

fn read(path: &Path) -> Value {
    if !regular(path) {
        return Value::Null;
    }
    provider_store::read(path)
        .ok()
        .flatten()
        .unwrap_or_default()
}

fn key(raw: &str) -> Option<String> {
    let raw = raw.trim();
    ((8..=512).contains(&raw.len())
        && !raw.starts_with(['$', '{'])
        && raw.bytes().all(|byte| byte.is_ascii_graphic()))
    .then(|| raw.to_owned())
}

fn api_key(value: &Value) -> Option<String> {
    value.as_str().and_then(key)
}

fn credential(value: &Value) -> Option<String> {
    match value["type"].as_str().or(value["kind"].as_str()) {
        Some("api" | "key" | "api-key" | "api_key" | "apiKey") | None => api_key(&value["key"])
            .or_else(|| api_key(&value["apiKey"]))
            .or_else(|| api_key(&value["value"])),
        _ => None,
    }
}

const OPEN_IDS: [&str; 3] = ["opencode", "opencode-go", "opencodego"];

fn active_keys(
    directory: &Path,
    protected: &mut HashSet<String>,
) -> Option<HashMap<String, String>> {
    let mut keys = HashMap::new();
    let path = directory.join("opencode.db");
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(keys),
        Ok(metadata) if metadata.is_file() => {}
        _ => return None,
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_millis(100)).ok()?;
    let exists: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'credential' COLLATE NOCASE)",
            [],
            |row| row.get(0),
        )
        .ok()?;
    if !exists {
        return Some(keys);
    }
    let mut statement = db
        .prepare(
            "SELECT integration_id, value, active FROM credential
         WHERE integration_id IN (?1, ?2, ?3) ORDER BY active DESC, time_updated DESC",
        )
        .ok()?;
    let mut rows = statement.query(OPEN_IDS).ok()?;
    while let Some(row) = rows.next().ok()? {
        let id = row.get::<_, String>(0).ok()?;
        let raw = row.get_ref(1).ok()?.as_str().ok()?;
        if raw.len() > 65536 {
            return None;
        }
        let value = serde_json::from_str::<Value>(raw).ok()?;
        if let Some(secret) = credential(&value).or_else(|| api_key(&value)) {
            protected.insert(secret.clone());
            if matches!(row.get::<_, Option<i64>>(2).ok()?, Some(1) | None) {
                keys.entry(id).or_insert(secret);
            }
        }
    }
    Some(keys)
}

fn models(config: &Value) -> Vec<String> {
    config["models"]
        .as_object()
        .into_iter()
        .flat_map(|entries| entries.keys())
        .filter(|id| crate::session_create_record::valid_model(id))
        .take(cli_catalog_host::MAX_MODELS)
        .cloned()
        .collect()
}

fn managed(home: &Path, cli: &str) -> Vec<(String, String, String)> {
    let dir = account_subscription::official_root(home)
        .join("cli-keys")
        .join(cli);
    let mut accounts: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?;
            if !official_accounts::valid_id(id) {
                return None;
            }
            let row = read(&path);
            let secret = api_key(&row["apiKey"])?;
            let label = row["label"]
                .as_str()
                .map(str::trim)
                .filter(|label| !label.is_empty() && !label.contains(&secret))
                .unwrap_or(&id[..6])
                .chars()
                .filter(|ch| !ch.is_control())
                .take(64)
                .collect();
            Some((id.to_owned(), label, secret))
        })
        .collect();
    accounts.sort_by(|left, right| left.0.cmp(&right.0));
    accounts
}

fn custom(id: &str, config: &Value, opencode: bool) -> Option<Source> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return None;
    }
    let options = if opencode { &config["options"] } else { config };
    let secret = api_key(&options["apiKey"])?;
    let base = options["baseURL"].as_str()?.trim().trim_end_matches('/');
    let url = url::Url::parse(base).ok()?;
    if !(url.scheme() == "https"
        || (url.scheme() == "http"
            && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || base.contains(&secret)
        || id.contains(&secret)
    {
        return None;
    }
    let wire = match config["api"].as_str().or(config["npm"].as_str()) {
        Some("anthropic-messages" | "anthropic" | "messages" | "@ai-sdk/anthropic") => "messages",
        Some("openai-responses" | "responses" | "@ai-sdk/openai") => "responses",
        Some(
            "openai-completions"
            | "openai-compatible"
            | "chat_completions"
            | "@ai-sdk/openai-compatible",
        ) => "chat_completions",
        _ => return None,
    };
    let mut base = base.to_owned();
    if wire == "messages" && !base.ends_with("/v1") && !base.ends_with("/messages") {
        base.push_str("/v1");
    }
    let (prefix, vendor) = if opencode {
        ("oc", "OpenCode")
    } else {
        ("cc", "Command Code")
    };
    Some(Source {
        id: format!("builtin-{prefix}-{id}"),
        name: format!("{vendor} · {id}"),
        models: models(config),
        key: secret,
        base,
        wire: wire.into(),
    })
}

pub fn discover(home: &Path) -> Vec<Source> {
    let current = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let env = |name: &str| {
        (current.as_deref() == Some(home))
            .then(|| std::env::var(name).ok())
            .flatten()
    };
    let data = env("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"))
        .join("opencode");
    let settings = env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| home.join(".config"))
        .join("opencode");
    let mut protected = HashSet::new();
    let mut open_config = serde_json::Map::new();
    for file in ["opencode.json", "opencode.jsonc"] {
        let path = settings.join(file);
        if regular(&path) {
            if let Some(Value::Object(entries)) = cli_catalog_host::read_open_code_providers(&path)
            {
                for id in OPEN_IDS {
                    if let Some(entry) = entries.get(id) {
                        protected.extend(api_key(&entry["options"]["apiKey"]));
                    }
                }
                open_config.extend(entries);
            }
        }
    }
    let command_config = read(&home.join(".commandcode/providers.json"));
    let active = active_keys(&data, &mut protected);
    let auth = read(&data.join("auth.json"));
    for id in OPEN_IDS {
        protected.extend(credential(&auth[id]));
    }
    let open_env = env("OPENCODE_API_KEY").and_then(|raw| key(&raw));
    protected.extend(open_env.clone());
    let command_keys = [
        env("COMMAND_CODE_API_KEY").and_then(|raw| key(&raw)),
        env("CMD_API_KEY").and_then(|raw| key(&raw)),
        api_key(&read(&home.join(".commandcode/auth.json"))["apiKey"]),
    ];
    protected.extend(command_keys.iter().flatten().cloned());
    let open_accounts = managed(home, "opencode");
    let command_accounts = managed(home, "commandcode");
    let mut sources = Vec::new();
    for (id, label) in [
        ("opencode-go", "OpenCode Go"),
        ("opencode", "OpenCode Zen"),
        ("commandcode", "Command Code"),
    ] {
        let command = id == "commandcode";
        let alias = if id == "opencode-go" {
            "opencodego"
        } else {
            id
        };
        let config = open_config
            .get(id)
            .or_else(|| open_config.get(alias))
            .unwrap_or(&Value::Null);
        let configured = if command { Vec::new() } else { models(config) };
        let local = if command {
            if matches!(
                env("COMMANDCODE_API_ENV").as_deref(),
                Some("staging" | "local")
            ) {
                None
            } else {
                command_keys.iter().flatten().next().cloned()
            }
        } else if let Some(active) = &active {
            open_env
                .clone()
                .or_else(|| active.get(id).or_else(|| active.get(alias)).cloned())
                .or_else(|| credential(&auth[id]))
                .or_else(|| credential(&auth[alias]))
                .or_else(|| {
                    let options = &config["options"];
                    options["baseURL"]
                        .is_null()
                        .then(|| api_key(&options["apiKey"]))
                        .flatten()
                })
        } else {
            open_env.clone()
        };
        let mut add = |suffix: &str, hint: &str, secret: String| {
            sources.push(Source {
                id: format!("builtin-{id}{suffix}"),
                name: format!("{label}{hint}"),
                models: configured.clone(),
                key: secret,
                base: String::new(),
                wire: String::new(),
            });
        };
        if let Some(secret) = local {
            add("", "", secret);
        }
        for (account, name, secret) in if command {
            &command_accounts
        } else {
            &open_accounts
        } {
            protected.insert(secret.clone());
            add(
                &format!("-{account}"),
                &format!(" · {name}"),
                secret.clone(),
            );
        }
    }
    if active.is_none() {
        return sources;
    }
    for (opencode, entries) in [
        (true, Some(&open_config)),
        (false, command_config["provider"].as_object()),
    ] {
        for (id, config) in entries.into_iter().flatten() {
            if let Some(source) = custom(id, config, opencode) {
                if !protected.contains(&source.key) {
                    sources.push(source);
                }
            }
        }
    }
    sources
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> PathBuf {
        let path = std::env::temp_dir().join(crate::random_id::random_uuid_v4().unwrap());
        fs::create_dir(&path).unwrap();
        path
    }

    fn store(path: PathBuf, data: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data.to_string()).unwrap();
    }

    #[test]
    fn local_keys_are_separate_from_named_accounts_and_custom_urls() {
        let home = fixture();
        let directory = home.join(".local/share/opencode");
        store(
            directory.join("auth.json"),
            json!({
                "opencode-go":{"type":"api","key":"mock-go-key"}
            }),
        );
        store(
            home.join(".config/opencode/opencode.json"),
            json!({"provider":{
                "opencode":{"options":{"apiKey":"mock-zen-key"}},
                "no-key":{"npm":"@ai-sdk/openai","options":{"baseURL":"https://example.org/v1"}},
                "custom":{"npm":"@ai-sdk/anthropic","options":{"baseURL":"https://example.org","apiKey":"mock-custom-key"}},
                "unsafe":{"npm":"@ai-sdk/openai","options":{"baseURL":"https://example.org","apiKey":"{env:HOME}"}},
                "reused":{"npm":"@ai-sdk/openai","options":{"baseURL":"https://example.org","apiKey":"mock-go-key"}}
            }}),
        );
        store(
            home.join(".commandcode/auth.json"),
            json!({"apiKey":"mock-command-key"}),
        );
        store(
            home.join(".commandcode/providers.json"),
            json!({"provider":{
                "flash":{"baseURL":"https://example.org/v1/","api":"openai-completions","apiKey":"mock-flash-key","models":{"deepseek-flash":{}}},
                "unsafe":{"baseURL":"https://example.org/?auth=abc","api":"openai-completions","apiKey":"mock-invalid"}
            }}),
        );
        let root = account_subscription::official_root(&home).join("cli-keys");
        for lane in ["opencode", "commandcode"] {
            store(
                root.join(lane).join("0123456789abcdef.json"),
                json!({"label":"team","apiKey":"team-secret"}),
            );
            store(
                root.join(lane).join("bad.json"),
                json!({"apiKey":"bad-secret"}),
            );
        }
        let sources = discover(&home);
        assert_eq!(sources.len(), 8);
        let find = |id: &str| sources.iter().find(|item| item.id == id).unwrap();
        assert_eq!(find("builtin-opencode-go").key, "mock-go-key");
        assert_eq!(find("builtin-opencode").key, "mock-zen-key");
        assert_eq!(find("builtin-commandcode").key, "mock-command-key");
        for id in ["opencode-go", "opencode", "commandcode"] {
            let item = find(&format!("builtin-{id}-0123456789abcdef"));
            assert_eq!(item.key, "team-secret");
            assert!(item.name.ends_with("team") && item.base.is_empty());
        }
        let custom = find("builtin-oc-custom");
        assert_eq!(custom.base, "https://example.org/v1");
        assert_eq!(custom.wire, "messages");
        let flash = find("builtin-cc-flash");
        assert_eq!(flash.wire, "chat_completions");
        assert_eq!(flash.models, ["deepseek-flash"]);
        assert!(!directory.join("opencode.db").exists());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn inaccessible_database_blocks_stale_keys_and_byok_but_legacy_schema_works() {
        let home = fixture();
        let directory = home.join(".local/share/opencode");
        store(
            directory.join("auth.json"),
            json!({"opencode-go":{"key":"stale-key"}}),
        );
        store(
            home.join(".commandcode/providers.json"),
            json!({"provider":{
                "chat":{"apiKey":"other-key","api":"openai-completions","baseURL":"https://example.org/v1"}
            }}),
        );
        let file = directory.join("opencode.db");
        let db = Connection::open(&file).unwrap();
        db.execute_batch("CREATE TABLE legacy(id TEXT)").unwrap();
        assert_eq!(discover(&home).len(), 2);
        db.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(discover(&home).is_empty());
        db.execute_batch("ROLLBACK; CREATE TABLE credential(unknown TEXT)")
            .unwrap();
        assert!(discover(&home).is_empty());
        drop(db);
        fs::write(file, "corrupt database").unwrap();
        assert!(discover(&home).is_empty());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn jsonc_preserves_urls_and_blocks_overridden_official_secrets() {
        let home = fixture();
        let config = home.join(".config/opencode");
        store(
            config.join("opencode.json"),
            json!({"provider":{
                "opencode":{"options":{"apiKey":"overridden-key"}}
            }}),
        );
        fs::write(config.join("opencode.jsonc"), r#"{
            "provider": { // trailing comment
                "opencode": {"options":{"apiKey":"current-key"}},
                "local": {
                    "npm":"@ai-sdk/openai-compatible",
                    "name":"quote \" // /* marker */",
                    "options":{"baseURL":"https://example.org/v1","apiKey":"separate-key",},
                    "models":{"sample":{}, /* ok */ },
                },
                "blocked": {"npm":"@ai-sdk/openai","options":{"apiKey":"overridden-key","baseURL":"https://example.org/v1"}},
            }, // final comma
        }"#).unwrap();
        let sources = discover(&home);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].key, "current-key");
        assert_eq!(sources[1].base, "https://example.org/v1");
        assert_eq!(sources[1].models, ["sample"]);
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn database_keys_take_precedence_without_accepting_oauth_or_inactive_rows() {
        let home = fixture();
        let directory = home.join(".local/share/opencode");
        store(
            directory.join("auth.json"),
            json!({
                "opencodego":{"type":"api","key":"legacy-secret"}
            }),
        );
        store(
            home.join(".commandcode/providers.json"),
            json!({"provider":{
                "blocked":{"apiKey":"legacy-secret","api":"openai-completions","baseURL":"https://example.org/v1"}
            }}),
        );
        let db = Connection::open(directory.join("opencode.db")).unwrap();
        db.execute_batch(r#"
          CREATE TABLE credential(integration_id TEXT, value TEXT, active INTEGER, time_updated INTEGER);
          INSERT INTO credential VALUES
          ('opencode-go','{"type":"key","key":"active-value"}',1,1),
          ('opencode-go','{"type":"key","key":"inactive-value"}',0,2),
          ('opencode','{"type":"oauth","key":"oauth-secret"}',1,3),
          ('opencode','{"type":"key","key":"default-value"}',NULL,1);
        "#).unwrap();
        drop(db);
        let sources = discover(&home);
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].key, "active-value");
        assert_eq!(sources[1].key, "default-value");
        fs::remove_dir_all(home).unwrap();
    }
}
