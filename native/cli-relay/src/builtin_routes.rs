use crate::aux_transport::{direct_client, ResolvedAuxTarget};
use multicc_core::{
    builtin_sources::{discover, Source},
    provider_store,
    session_create_record::valid_model,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

const WIRES: [&str; 3] = ["chat_completions", "messages", "responses"];

pub fn is_source(id: &str) -> bool {
    vendor(id).is_some() || id.starts_with("builtin-oc-") || id.starts_with("builtin-cc-")
}

fn vendor(id: &str) -> Option<&'static str> {
    [
        ("builtin-opencode-go", "go"),
        ("builtin-opencode", "zen"),
        ("builtin-commandcode", "cmd"),
    ]
    .into_iter()
    .find_map(|(prefix, kind)| {
        (id == prefix
            || id
                .strip_prefix(prefix)
                .and_then(|suffix| suffix.strip_prefix('-'))
                .is_some_and(multicc_core::official_accounts::valid_id))
        .then_some(kind)
    })
}

fn default_model<'a>(kind: &str, available: &'a BTreeMap<String, &'static str>) -> Option<&'a str> {
    let preferred = if kind == "cmd" {
        "deepseek/deepseek-v4.1-flash"
    } else {
        "deepseek-v4.1-flash"
    };
    available
        .get_key_value(preferred)
        .or_else(|| available.first_key_value())
        .map(|(model, _)| model.as_str())
}

fn cache(home: &Path, kind: &str) -> PathBuf {
    home.join(".multicc/catalogs")
        .join(format!("builtin-{kind}.json"))
}

fn model_map(value: &Value) -> BTreeMap<String, &'static str> {
    let mut models = BTreeMap::new();
    for wire in WIRES {
        for id in value[wire]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if valid_model(id) {
                models.insert(id.to_owned(), wire);
            }
        }
    }
    models
}

fn models(home: &Path, kind: &str) -> BTreeMap<String, &'static str> {
    if let Ok(Some(data)) = provider_store::read(&cache(home, kind)) {
        let rows = model_map(&data);
        if !rows.is_empty() {
            return rows;
        }
    }
    let bundled: Value =
        serde_json::from_str(include_str!("builtin_models.json")).expect("bundled model catalog");
    model_map(&bundled[kind])
}

fn project_models(data: &Value, kind: &str) -> Value {
    let mut grouped = json!({"chat_completions":[],"messages":[],"responses":[]});
    for row in data["data"].as_array().into_iter().flatten().take(1000) {
        let Some(id) = row["id"].as_str().filter(|id| valid_model(id)) else {
            continue;
        };
        let wire = if kind == "cmd" {
            let endpoints = &row["supported_endpoints"];
            let supports = |path: &str| {
                endpoints
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|item| item == path))
            };
            if id.starts_with("gpt-") && supports("/responses") {
                "responses"
            } else if supports("/chat/completions") {
                "chat_completions"
            } else if supports("/messages") {
                "messages"
            } else if supports("/responses") {
                "responses"
            } else {
                continue;
            }
        } else {
            match row["recommended_api"].as_str() {
                Some("chat-completions") => "chat_completions",
                Some("responses") => "responses",
                Some("messages") => "messages",
                _ => continue,
            }
        };
        grouped[wire].as_array_mut().unwrap().push(json!(id));
    }
    grouped
}

async fn refresh(path: PathBuf, kind: &'static str) -> Option<()> {
    let url = match kind {
        "go" => "https://opencode.ai/inference/go/v1/models",
        "zen" => "https://opencode.ai/inference/v1/models",
        "cmd" => "https://api.commandcode.ai/provider/v1/models",
        _ => return None,
    };
    let mut response = direct_client()
        .ok()?
        .get(url)
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len() + chunk.len() > 2_097_152 {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || {
        let grouped = project_models(&serde_json::from_slice(&bytes).ok()?, kind);
        if model_map(&grouped).is_empty() {
            return None;
        }
        std::fs::create_dir_all(path.parent()?).ok()?;
        provider_store::atomic_write(&path, &grouped).ok()
    })
    .await
    .ok()?
}

pub fn append_catalog(home: &Path, rows: &mut Vec<Value>) {
    let mut catalogs = BTreeMap::new();
    for source in discover(home) {
        if rows.iter().any(|row| row["id"] == source.id) {
            continue;
        }
        let mut options = source.models;
        if let Some(kind) = vendor(&source.id) {
            let available = catalogs.entry(kind).or_insert_with(|| {
                let path = cache(home, kind);
                let fresh = path
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .ok()
                    .and_then(|stamp| stamp.elapsed().ok())
                    .is_some_and(|age| age.as_secs() < 3600);
                if !fresh {
                    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                        runtime.spawn(refresh(path, kind));
                    }
                }
                models(home, kind)
            });
            let default = default_model(kind, available);
            options = available.keys().cloned().collect();
            if let Some(index) = options.iter().position(|id| Some(id.as_str()) == default) {
                options.swap(0, index);
            }
        }
        options.retain(|model| !model.contains(&source.key));
        let anthropic = source.wire == "messages";
        let protocol = if anthropic {
            "anthropic"
        } else {
            "openai_responses"
        };
        rows.push(json!({
            "id":source.id,"name":source.name,"builtinSource":true,"compatibleClis":["builtin"],
            "model":options.first(),"modelOptions":options,"hasToken":true,
            "protocol":protocol,"apiFormat":protocol,"appType":if anthropic {"claude"} else {"codex"}
        }));
    }
}

// Saved providers take precedence, matching append_catalog's duplicate filtering.
pub fn use_local(root: &Path, home: &Path, id: &str) -> Result<bool, String> {
    Ok(is_source(id)
        && multicc_core::provider_catalog::lookup(root, home, "", id)
            .map_err(|_| "provider lookup failed")?
            .is_none())
}

pub fn source(home: &Path, id: &str) -> Result<Source, String> {
    discover(home)
        .into_iter()
        .find(|source| source.id == id)
        .ok_or_else(|| "本机线路不可用，请检查 OpenCode 或 Command Code 的账号和配置".to_owned())
}

pub fn resolve(
    root: &Path,
    home: &Path,
    id: &str,
    requested: Option<&str>,
) -> Result<(String, ResolvedAuxTarget), String> {
    if multicc_core::provider_catalog::lookup(root, home, "", id)
        .map_err(|_| "provider lookup failed")?
        .is_some()
    {
        return Err("本机线路 ID 与已保存的 Provider 冲突，请检查线路配置".into());
    }
    let source = source(home, id)?;
    let kind = vendor(id);
    let mut headers = BTreeMap::new();
    let raw = requested.map(str::trim).filter(|model| !model.is_empty());
    let raw = raw
        .and_then(|model| {
            model
                .strip_prefix(id)
                .and_then(|rest| rest.strip_prefix('/'))
        })
        .or(raw);
    let (base, wire, model) = if let Some(kind) = kind {
        let prefix = match kind {
            "cmd" => "commandcode/",
            "go" => "opencode-go/",
            _ => "opencode/",
        };
        let available = models(home, kind);
        let raw = raw
            .or_else(|| default_model(kind, &available))
            .ok_or("该线路没有可用模型")?;
        let model = raw
            .strip_prefix(prefix)
            .or_else(|| {
                (kind == "go")
                    .then(|| raw.strip_prefix("opencodego/"))
                    .flatten()
            })
            .unwrap_or(raw);
        let wire = available
            .get(model)
            .ok_or("当前本机线路不支持所选模型，请刷新模型目录或更换线路")?;
        let base = if kind == "cmd" {
            if std::env::var("CMD_ZDR").as_deref() == Ok("1") {
                headers.insert("x-cmd-zdr".into(), "1".into());
            }
            "https://api.commandcode.ai/provider/v1".to_owned()
        } else {
            let plan = if kind == "go" { "go/" } else { "" };
            let api = if *wire == "messages" {
                "anthropic"
            } else {
                "openai"
            };
            format!("https://opencode.ai/inference/{plan}{api}/v1")
        };
        headers.insert(
            "user-agent".into(),
            concat!("MultiCC-Builtin/", env!("CARGO_PKG_VERSION")).into(),
        );
        (base, wire.to_string(), model.to_owned())
    } else {
        let model = raw
            .or_else(|| source.models.first().map(String::as_str))
            .ok_or("请为本机自定义线路选择模型")?;
        (source.base, source.wire, model.to_owned())
    };
    if !valid_model(&model) {
        return Err("本机线路模型 ID 无效".into());
    }
    let suffix = match wire.as_str() {
        "messages" => "/messages",
        "responses" => "/responses",
        "chat_completions" => "/chat/completions",
        _ => return Err("本机线路协议不受支持".into()),
    };
    let url = if base.ends_with(suffix) {
        base
    } else {
        format!("{base}{suffix}")
    };
    if wire == "messages" {
        headers.insert("anthropic-version".into(), "2023-06-01".into());
        headers.insert("x-api-key".into(), source.key);
    } else {
        headers.insert("authorization".into(), format!("Bearer {}", source.key));
    }
    Ok((
        source.name,
        ResolvedAuxTarget {
            protocol: if wire == "messages" {
                "anthropic"
            } else {
                "openai"
            }
            .into(),
            wire,
            model,
            url,
            headers,
            official: false,
            codex_official: false,
            binding: None,
            allowed_ips: vec![],
        },
    ))
}

pub fn set_session(target: &mut ResolvedAuxTarget, id: &str, session: &str) {
    if let Some(kind) = vendor(id) {
        let header = if kind == "cmd" {
            "commandcode-session-id"
        } else {
            "x-opencode-session"
        };
        let origin = if kind == "cmd" {
            "https://api.commandcode.ai/provider/v1/"
        } else {
            "https://opencode.ai/inference/"
        };
        if target.url.starts_with(origin) {
            target.headers.insert(header.into(), session.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_only_accept_supported_model_endpoints() {
        let open = project_models(
            &json!({"data":[
                {"id":"model-a","recommended_api":"chat-completions","api":{"chat-completions":{"base_url":"https://unexpected.invalid"}}},
                {"id":"model-b","recommended_api":"interactions"},
                {"id":"bad model","recommended_api":"messages"}
            ]}),
            "go",
        );
        assert_eq!(
            model_map(&open),
            BTreeMap::from([("model-a".to_string(), "chat_completions")])
        );
        assert!(!open.to_string().contains("unexpected"));
        let command = project_models(
            &json!({"data":[
                {"id":"gpt-test","supported_endpoints":["/chat/completions","/responses"]},
                {"id":"vendor/model","supported_endpoints":["/messages"]},
                {"id":"image","supported_endpoints":["/images"]}
            ]}),
            "cmd",
        );
        assert_eq!(
            model_map(&command),
            BTreeMap::from([
                ("gpt-test".to_string(), "responses"),
                ("vendor/model".to_string(), "messages")
            ])
        );
        assert!(!is_source("builtin-opencode-legacy"));
        assert!(!is_source("builtin-commandcodeX"));
    }
}
