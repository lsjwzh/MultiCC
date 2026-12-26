//! Public display and Aux capability projections of the same provider records.
//! Credentials are inspected locally. Only the masked display value leaves this module.
use crate::{
    codex_models, js::serde::truthy, provider_catalog, provider_registry,
    provider_settings_config as settings, provider_writes,
};
use serde_json::{json, Value};
use std::path::Path;

pub struct Catalog {
    pub providers: Vec<Value>,
    pub aux: Value,
}

fn string(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
fn models(catalog: &Value) -> Vec<Value> {
    catalog["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m.get("model").filter(|v| truthy(v)).cloned())
        .collect()
}
fn masked(token: &str) -> String {
    let u = token.encode_utf16().collect::<Vec<_>>();
    if u.is_empty() {
        String::new()
    } else if u.len() <= 10 {
        "***".into()
    } else {
        format!(
            "{}…{}",
            String::from_utf16_lossy(&u[..6]),
            String::from_utf16_lossy(&u[u.len() - 4..])
        )
    }
}
pub(crate) fn official_models(home: &Path, account: &Value) -> Vec<Value> {
    let dir = match account.as_str() {
        Some(id)
            if id.len() == 16
                && id
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) =>
        {
            home.join(".multicc/official-accounts/codex").join(id)
        }
        Some(_) => return vec![],
        None => home.join(".codex"),
    };
    codex_models::load(&dir.to_string_lossy())
        .ok()
        .and_then(|v| serde_json::from_str(&v).ok())
        .map(|v| models(&v))
        .unwrap_or_default()
}

/// Extracts the provider's configured upstream base URL using the same rules
/// as catalog projection (Claude `ANTHROPIC_BASE_URL`, Codex `originalBaseUrl`
/// or `base_url`; virtual providers have no concrete base URL).
pub fn provider_base_url(record: &Value) -> String {
    if truthy(&record["virtual"]) {
        return String::new();
    }
    let Ok(cfg) = provider_catalog::config_of(record) else {
        return String::new();
    };
    if string(&record["appType"]) == "claude" {
        string(&cfg["env"]["ANTHROPIC_BASE_URL"]).to_owned()
    } else {
        let raw_base = provider_writes::toml_value(cfg.get("config"), "base_url");
        cfg["proxyTarget"]["originalBaseUrl"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or(raw_base)
    }
}

/// Resolves a concrete provider's base URL by `(app_type, id)`, falling back
/// to an unscoped lookup when `app_type` does not match (for example cross-CLI
/// Auto routes).
pub fn resolve_provider_base_url(
    data_root: &Path,
    home: &Path,
    app_type: &str,
    id: &str,
) -> Option<String> {
    let trimmed = id.trim();
    if trimmed.is_empty() || trimmed == "_default_" {
        return None;
    }
    if provider_registry::NativeProviderLine::parse(trimmed).is_some() {
        return None;
    }
    let row = provider_catalog::lookup(data_root, home, app_type, trimmed)
        .ok()
        .flatten()
        .or_else(|| {
            (!app_type.is_empty())
                .then(|| {
                    provider_catalog::lookup(data_root, home, "", trimmed)
                        .ok()
                        .flatten()
                })
                .flatten()
        })?;
    let base = provider_base_url(&row);
    (!base.is_empty()).then_some(base)
}

fn project(
    p: &Value,
    catalog_models: impl FnOnce(Option<&str>, bool) -> Vec<Value>,
) -> Result<(Value, Option<Value>), &'static str> {
    let cfg = provider_catalog::config_of(p).map_err(|_| "invalid provider settings")?;
    let kind = string(&p["appType"]);
    let claude = kind == "claude";
    let fmt = settings::normalize_api_format(p.get("apiFormat"), Some(kind));
    let env = &cfg["env"];
    let toml = |key| provider_writes::toml_value(cfg.get("config"), key);
    let raw_base = toml("base_url");
    let base = if claude {
        string(&env["ANTHROPIC_BASE_URL"])
    } else {
        cfg["proxyTarget"]["originalBaseUrl"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&raw_base)
    };
    let model = if claude {
        string(&env["ANTHROPIC_MODEL"]).into()
    } else {
        toml("model")
    };
    let auth = &cfg["auth"];
    let token = if claude {
        env["ANTHROPIC_AUTH_TOKEN"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(string(&env["ANTHROPIC_API_KEY"]))
    } else {
        auth["OPENAI_API_KEY"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(string(&auth["tokens"]["access_token"]))
    };
    let extras = models(&cfg["modelCatalog"]);
    let mut options = vec![json!(model)];
    let mut aliases = json!({});
    if claude {
        for &(tier, key) in settings::ALIAS_TIER_KEYS {
            if truthy(&env[key]) {
                options.push(env[key].clone());
                aliases[tier] =
                    json!({"model":env[key],"name":string(&env[format!("{key}_NAME")])});
            }
        }
    }
    options.extend_from_slice(&extras);
    if claude
        && aliases.get("fable").is_none()
        && settings::is_zhipu_base_url(env.get("ANTHROPIC_BASE_URL"))
    {
        aliases["fable"] = settings::zhipu_fable_alias();
        options.push(aliases["fable"]["model"].clone());
    }
    let official = if claude {
        base.is_empty()
    } else {
        provider_catalog::official_codex(p)
    };
    let account = cfg["officialAccount"]["id"].as_str();
    let options = if !claude && base.is_empty() {
        catalog_models(account, official)
    } else {
        settings::unique_models(&options)
            .into_iter()
            .map(Value::String)
            .collect()
    };
    let binding = &p["egressBinding"];
    let mut public = json!({
        "id":p["id"],"appType":kind,"apiFormat":fmt,"protocol":fmt,"wireApi":if claude {"messages"} else {"responses"},
        "compatibleClis":provider_registry::compatible_clis(fmt,!base.is_empty() && !token.is_empty()),
        "name":p["name"],"builtinOfficial":p["builtinOfficial"]==true,"activeAccountId":p["activeAccountId"],
        "needsLogin":p["needsLogin"]==true,"accountEmail":p["accountEmail"],"subscription":p["subscription"],
        "isDefaultOfficial":p["isDefaultOfficial"]==true,"quotaKind":p["quotaKind"],
        "egressIpAllowlist":provider_writes::normalize_egress_ip_allowlist(p.get("egressIpAllowlist")),
        "egressBinding":binding["pluginId"].as_str().zip(binding["profileId"].as_str()).map(|(plugin,profile)|json!({"pluginId":plugin,"profileId":profile})),
        "quotaGuard":crate::quota_guard::normalize_provider_quota_guard(p.get("quotaGuard")),
        "source":p["source"].as_str().filter(|s|!s.is_empty()).unwrap_or("local"),"baseUrl":base,"model":model,
        "modelOptions":options,"aliasOnly":claude && !base.is_empty() && model.is_empty(),"aliasMap":aliases,
        "tokenMask":masked(token),"hasToken":!token.is_empty(),"isOfficial":official,"officialAccountId":account,
        "cliRelay":cfg["cliRelay"]==true || cfg["relayMode"]=="cli"
    });
    if truthy(&p["virtual"]) {
        public["virtual"] = p["virtual"].clone();
        public["isOfficial"] = false.into();
        public["hasToken"] = false.into();
        public["tokenMask"] = "".into();
        public["baseUrl"] = "".into();
        public["compatibleClis"] = json!([kind, format!("{kind}-exp")]);
    }
    let target = if claude
        && ((!base.is_empty() && !token.is_empty())
            || p["id"] == "claude-official"
            || account.is_some())
    {
        Some((
            "messages",
            if options.is_empty() {
                json!(["haiku", "sonnet", "opus", "fable"])
            } else {
                json!(options)
            },
        ))
    } else if !claude && official {
        Some(("responses", json!(options)))
    } else if kind == "codex"
        && !string(&auth["OPENAI_API_KEY"]).is_empty()
        && !raw_base.is_empty()
        && !raw_base.contains("localhost")
        && !raw_base.contains("127.0.0.1")
    {
        let available_models = if cfg["modelCatalog"]["models"].is_array() {
            extras
        } else if !model.is_empty() {
            vec![model.into()]
        } else {
            vec![]
        };
        Some((
            if toml("wire_api") == "chat_completions" {
                "chat_completions"
            } else {
                "responses"
            },
            json!(available_models),
        ))
    } else {
        None
    };
    let aux = target.map(|(wire, options)| {
        json!({"id":p["id"],"name":p["name"],"modelOptions":options,
        "wireApi":wire,"available":true,"unavailableReason":null,"limit":null})
    });
    Ok((public, aux))
}

/// Projection for a live CLI host. Its account-specific model resolver can
/// have newer entitlement data than the file on disk.
pub fn host_summary(p: &Value, port: &str) -> Result<(Value, bool), &'static str> {
    let mut row = p.clone();
    if p["appType"] == "codex" {
        row["settingsConfig"] = super::provider_routing::effective_codex(p, port);
    }
    let mut needs_models = false;
    let (mut summary, _) = project(&row, |_, _| {
        needs_models = true;
        vec![]
    })?;
    if p["appType"] == "codex" && !truthy(&p["virtual"]) {
        summary["isOfficial"] = provider_catalog::official_codex(p).into();
    }
    if p["appType"] == "codex" && !needs_models {
        let mut ordered = Vec::new();
        for model in std::iter::once(summary["model"].clone())
            .chain(models(&row["settingsConfig"]["modelCatalog"]))
        {
            if truthy(&model) && !ordered.contains(&model) {
                ordered.push(model);
            }
        }
        summary["modelOptions"] = ordered.into();
    }
    Ok((summary, needs_models))
}

pub fn read(root: &Path, home: &Path) -> Result<Catalog, &'static str> {
    let mut providers = Vec::new();
    let mut aux = json!({"anthropic":[],"openai":[]});
    let rows =
        provider_catalog::list(root, home, "").map_err(|_| "provider catalog unavailable")?;
    for p in rows {
        let (summary, target) = project(&p, |account, official| {
            if official {
                official_models(home, &json!(account))
            } else {
                vec![]
            }
        })?;
        providers.push(summary);
        if let Some(target) = target {
            let protocol = if p["appType"] == "codex" {
                "openai"
            } else {
                "anthropic"
            };
            aux[protocol]
                .as_array_mut()
                .expect("protocol array")
                .push(target);
        }
    }
    Ok(Catalog { providers, aux })
}

pub fn summarize(home: &Path, record: &Value) -> Result<Value, &'static str> {
    project(record, |account, official| {
        if official {
            official_models(home, &json!(account))
        } else {
            vec![]
        }
    })
    .map(|(summary, _)| summary)
}

/// Private input to the Aux transport. Callers must never serialize this as a catalog row.
pub struct AuxProvider {
    pub record: Value,
    pub config: Value,
    pub wire: String,
    pub model: String,
    pub base: String,
    pub official: bool,
}
pub fn aux_provider(
    root: &Path,
    home: &Path,
    protocol: &str,
    id: &str,
) -> Result<AuxProvider, String> {
    let kind = if protocol == "openai" {
        "codex"
    } else {
        "claude"
    };
    let rows =
        provider_catalog::list(root, home, kind).map_err(|_| "provider catalog unavailable")?;
    let p = rows
        .into_iter()
        .find(|p| p["id"] == id)
        .ok_or("provider not found")?;
    let cfg = provider_catalog::config_of(&p).map_err(|_| "provider settings unavailable")?;
    let (summary, target) = project(&p, |account, official| {
        if official {
            official_models(home, &json!(account))
        } else {
            vec![]
        }
    })?;
    let base = provider_writes::toml_value(cfg.get("config"), "base_url");
    let dto = target.ok_or_else(|| {
        if kind == "claude" {
            "provider has no HTTP credentials"
        } else if string(&cfg["auth"]["OPENAI_API_KEY"]).is_empty() {
            "OAuth provider has no API key"
        } else if base.is_empty() {
            "provider has no base_url"
        } else {
            "local proxy has no direct target"
        }
    })?;
    let model = summary["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| dto["modelOptions"][0].as_str())
        .unwrap_or_default()
        .to_owned();
    Ok(AuxProvider {
        record: p,
        config: cfg,
        wire: string(&dto["wireApi"]).into(),
        model,
        base,
        official: summary["isOfficial"] == true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_base_url_extracts_claude_codex_and_virtual_shapes() {
        let claude = json!({
            "appType": "claude",
            "settingsConfig": {
                "env": {
                    "ANTHROPIC_BASE_URL": "https://relay.example.com/claude-proxy/abc/remote"
                }
            }
        });
        assert_eq!(
            provider_base_url(&claude),
            "https://relay.example.com/claude-proxy/abc/remote"
        );

        let codex = json!({
            "appType": "codex",
            "settingsConfig": {
                "config": "base_url = \"https://api.example.com/v1\"\nmodel = \"gpt-5\"\n"
            }
        });
        assert_eq!(provider_base_url(&codex), "https://api.example.com/v1");

        let codex_proxy = json!({
            "appType": "codex",
            "settingsConfig": {
                "config": "base_url = \"http://127.0.0.1:8080/v1\"\n",
                "proxyTarget": { "originalBaseUrl": "https://upstream.example.com/v1" }
            }
        });
        assert_eq!(
            provider_base_url(&codex_proxy),
            "https://upstream.example.com/v1"
        );

        let virtual_provider = json!({
            "appType": "claude",
            "virtual": { "strategy": "priority" },
            "settingsConfig": {
                "env": { "ANTHROPIC_BASE_URL": "https://ignored.example.com" }
            }
        });
        assert_eq!(provider_base_url(&virtual_provider), "");
    }

    #[test]
    fn resolve_provider_base_url_handles_lookup_fallback_and_sentinels() {
        let dir =
            std::env::temp_dir().join(format!("multicc-provider-base-url-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            dir.join("providers.json"),
            json!([
                {
                    "id": "relay-claude",
                    "appType": "claude",
                    "settingsConfig": {
                        "env": { "ANTHROPIC_BASE_URL": "https://relay.example.com/claude-proxy/abc/remote" }
                    }
                },
                {
                    "id": "panel-codex",
                    "appType": "codex",
                    "settingsConfig": {
                        "config": "base_url = \"https://panel.example.com/v1\"\n"
                    }
                },
                {
                    "id": "virt-1",
                    "appType": "claude",
                    "virtual": { "strategy": "priority" },
                    "settingsConfig": {
                        "env": { "ANTHROPIC_BASE_URL": "https://ignored.example.com" }
                    }
                }
            ])
            .to_string(),
        )
        .unwrap();

        assert_eq!(
            resolve_provider_base_url(&dir, &home, "claude", "relay-claude").as_deref(),
            Some("https://relay.example.com/claude-proxy/abc/remote")
        );
        // Cross-CLI Auto route fallback: querying with "codex" still finds a claude provider by id.
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "codex", "relay-claude").as_deref(),
            Some("https://relay.example.com/claude-proxy/abc/remote")
        );
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "codex", "panel-codex").as_deref(),
            Some("https://panel.example.com/v1")
        );
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "claude", "virt-1"),
            None
        );
        assert_eq!(resolve_provider_base_url(&dir, &home, "claude", ""), None);
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "claude", "_default_"),
            None
        );
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "claude", "claude-official"),
            None
        );
        assert_eq!(
            resolve_provider_base_url(&dir, &home, "claude", "missing"),
            None
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
