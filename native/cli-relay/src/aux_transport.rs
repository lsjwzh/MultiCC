//! Aux wire codecs used by the service worker. Request credentials stay in memory.
use multicc_core::{
    account_subscription as account,
    provider_catalog_snapshot::{aux_provider, AuxProvider},
    provider_credentials, provider_store,
    public_safety::sanitize_public_text,
};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};

static SHARED_DIRECT_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();

fn direct_client() -> Result<reqwest::Client, String> {
    if let Some(client) = SHARED_DIRECT_CLIENT.get() {
        return Ok(client.clone());
    }
    let client = multicc_core::tls::apply_extra_ca_certs(
        reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .tcp_keepalive(Duration::from_secs(30)),
    )
    .build()
    .map_err(|_| "Aux transport unavailable".to_string())?;
    Ok(SHARED_DIRECT_CLIENT.get_or_init(|| client).clone())
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn config(root: &Path) -> Value {
    let v = provider_store::read(&root.join("aux-config.json"))
        .ok()
        .flatten()
        .unwrap_or_default();
    let protocol = v["protocol"].as_str().unwrap_or(if v["cli"] == "codex" {
        "openai"
    } else {
        "anthropic"
    });
    json!({"protocol":if protocol.eq_ignore_ascii_case("openai"){"openai"}else{"anthropic"},"providerId":v["providerId"],"model":v["model"].as_str().map(str::trim).filter(|s|!s.is_empty())})
}

/// 返回 Aux 辅助模型配置摘要（不含密钥），供智能路由面板展示就绪状态。
pub fn status_summary(root: &Path) -> Value {
    let cfg = config(root);
    let provider_id = cfg["providerId"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let model = cfg["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    json!({
        "configured": provider_id.is_some(),
        "protocol": cfg["protocol"],
        "providerId": provider_id,
        "model": model,
    })
}
pub fn set_config(root: &Path, home: &Path, v: &Value) -> (u16, Value) {
    let fail = |s: &str| (400, json!({"ok":false,"error":s}));
    let protocol = text(&v["protocol"]).to_ascii_lowercase();
    if !matches!(protocol.as_str(), "anthropic" | "openai") {
        return fail("protocol 必须是 anthropic 或 openai");
    }
    let id = text(&v["providerId"]);
    if id.is_empty() {
        return fail("请选择 Provider");
    }
    let a = match aux_provider(root, home, &protocol, id) {
        Ok(a) => a,
        Err(e) => return fail(&format!("Provider 不支持 {protocol} HTTP 调用：{e}")),
    };
    let model = v["model"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&a.model);
    if model.is_empty() {
        return fail("请选择模型");
    }
    let mut cfg = json!({"protocol":protocol,"providerId":id,"model":model});
    if provider_store::atomic_write(&root.join("aux-config.json"), &cfg).is_err() {
        return (500, json!({"ok":false,"error":"Aux config write failed"}));
    }
    cfg["ok"] = true.into();
    cfg["wireApi"] = a.wire.into();
    (200, cfg)
}

/// Resolved Aux provider endpoint, credentials, and egress policy.
/// Reused across turns of a single `multicc-aux-agent` run so exit-IP checks
/// and provider resolution happen once instead of on every tool turn.
#[derive(Clone)]
pub struct ResolvedAuxTarget {
    pub protocol: String,
    pub wire: String,
    pub model: String,
    pub official: bool,
    pub codex_official: bool,
    pub url: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub binding: Option<multicc_core::egress_plugin::EgressBinding>,
    pub allowed_ips: Vec<String>,
}

impl ResolvedAuxTarget {
    pub fn meta_json(&self) -> Value {
        json!({
            "protocol": self.protocol,
            "wireApi": self.wire,
            "model": self.model,
        })
    }
}

/// Resolves the configured Aux provider from `<root>/aux-config.json` and
/// prepares endpoint URL, auth headers, and egress policy for multi-turn use.
pub fn resolve_target(root: &Path, home: &Path) -> Result<ResolvedAuxTarget, String> {
    let cfg = config(root);
    let protocol = text(&cfg["protocol"]).to_string();
    let a = aux_provider(root, home, &protocol, text(&cfg["providerId"]))
        .map_err(|e| format!("Aux Provider 不可用：{e}"))?;
    let model = cfg["model"].as_str().unwrap_or(&a.model);
    if model.is_empty() {
        return Err("Aux Provider 没有可用模型".into());
    }
    resolve_target_from_provider(home, &protocol, &a, model)
}

/// Resolves an arbitrary MultiCC provider (`claude` or `codex` pool, including
/// official OAuth accounts, API-key lines, and egress-bound lines) for multi-turn
/// `multicc-aux-agent` / built-in CLI execution.
pub fn resolve_target_for_provider(
    root: &Path,
    home: &Path,
    provider_id: &str,
    protocol_hint: Option<&str>,
    model_override: Option<&str>,
) -> Result<ResolvedAuxTarget, String> {
    let id = provider_id.trim();
    if id.is_empty() {
        return resolve_target(root, home);
    }
    let candidates: Vec<&str> = match protocol_hint
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("anthropic") => vec!["anthropic", "openai"],
        Some("openai" | "openai_responses") => vec!["openai", "anthropic"],
        _ => vec!["anthropic", "openai"],
    };
    let mut last_err = String::new();
    for proto in candidates {
        match aux_provider(root, home, proto, id) {
            Ok(a) => {
                let raw_model = model_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&a.model);
                let normalized_model = raw_model
                    .split_once('/')
                    .filter(|(prefix, rest)| *prefix == id && !rest.is_empty())
                    .map_or(raw_model, |(_, rest)| rest);
                let effective_model = if normalized_model.is_empty() {
                    a.model.trim()
                } else {
                    normalized_model
                };
                if effective_model.is_empty() {
                    return Err(format!("Provider `{id}` 没有可用模型，请在运行配置里指定模型"));
                }
                return resolve_target_from_provider(home, proto, &a, effective_model);
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("Provider `{id}` 不可用：{last_err}"))
}

pub fn collect_target_secrets(target: &ResolvedAuxTarget) -> Vec<String> {
    collect_secrets(&target.headers)
}

pub fn resolve_target_from_provider(
    home: &Path,
    protocol: &str,
    a: &AuxProvider,
    model: &str,
) -> Result<ResolvedAuxTarget, String> {
    if !matches!(
        a.wire.as_str(),
        "messages" | "responses" | "chat_completions"
    ) {
        return Err("不支持的 Aux wire API".into());
    }
    let binding = multicc_core::egress_plugin::parse_egress_binding(a.record.get("egressBinding"))
        .map_err(|_| "Aux Provider 专用出口配置无效")?;
    let mut headers = std::collections::BTreeMap::new();
    let mut resolved_model = model.to_string();
    let account_id = text(&a.config["officialAccount"]["id"]);
    if !account_id.is_empty() && !account::valid_account(account_id) {
        return Err("官方账号标识无效".into());
    }
    let codex_official = a.wire != "messages" && a.official;
    let url = if a.wire == "messages" {
        let env = &a.config["env"];
        headers.insert("anthropic-version".into(), "2023-06-01".into());
        let base = if a.official {
            let now = chrono::Utc::now().timestamp_millis();
            let token = if account_id.is_empty() {
                std::fs::read_to_string(account::cli_credentials_file(home))
                    .ok()
                    .and_then(|s| account::global_claude_token(&provider_credentials::cli(&s), now))
            } else {
                account::peek_claude_token(home, account_id, now)
            }
            .ok_or("Aux Provider 不可用：官方账号未登录")?;
            headers.insert("authorization".into(), format!("Bearer {token}"));
            headers.insert("anthropic-beta".into(), "oauth-2025-04-20".into());
            "https://api.anthropic.com"
        } else {
            if let Some(token) = env["ANTHROPIC_AUTH_TOKEN"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                headers.insert("authorization".into(), format!("Bearer {token}"));
            }
            if let Some(key) = env["ANTHROPIC_API_KEY"].as_str().filter(|s| !s.is_empty()) {
                headers.insert("x-api-key".into(), key.into());
            }
            for &(tier, key) in multicc_core::provider_settings_config::ALIAS_TIER_KEYS {
                if model.eq_ignore_ascii_case(tier) {
                    if let Some(mapped) = env[key].as_str().filter(|s| !s.is_empty()) {
                        resolved_model = mapped.to_string();
                    }
                }
            }
            text(&env["ANTHROPIC_BASE_URL"])
        };
        format!("{}/v1/messages?beta=true", base.trim_end_matches('/'))
    } else if a.official {
        let auth = provider_store::read(&account::codex_auth_file(home, account_id))
            .ok()
            .flatten()
            .unwrap_or_default();
        let cred = provider_credentials::codex_credential(
            &auth,
            chrono::Utc::now().timestamp_millis() as f64,
        );
        if cred["ok"] != true {
            return Err("Aux Provider 不可用：官方账号未登录".into());
        }
        multicc_cpr::codex_official::headers(
            &mut headers,
            text(&cred["accessToken"]),
            text(&cred["accountId"]),
        );
        "https://chatgpt.com/backend-api/codex/responses".into()
    } else {
        headers.insert(
            "authorization".into(),
            format!("Bearer {}", text(&a.config["auth"]["OPENAI_API_KEY"])),
        );
        let suffix = if a.wire == "responses" {
            "/responses"
        } else {
            "/chat/completions"
        };
        let base = a.base.trim_end_matches('/');
        if base.ends_with(suffix) {
            base.into()
        } else {
            format!("{base}{suffix}")
        }
    };
    let u = url::Url::parse(&url).map_err(|_| "Aux Provider URL 无效")?;
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some()
    {
        return Err("Aux Provider URL 无效".into());
    }
    Ok(ResolvedAuxTarget {
        protocol: protocol.to_string(),
        wire: a.wire.clone(),
        model: resolved_model,
        official: a.official,
        codex_official,
        url,
        headers,
        binding,
        allowed_ips: multicc_core::provider_writes::normalize_egress_ip_allowlist(
            a.record.get("egressIpAllowlist"),
        ),
    })
}

/// Reusable HTTP session for multi-turn Aux agent requests.
/// Builds the client (direct or egress proxy) and verifies exit IP once on connect.
pub struct AuxHttpSession {
    client: reqwest::Client,
    target: ResolvedAuxTarget,
    secrets: Vec<String>,
}

impl AuxHttpSession {
    pub async fn connect_from_config(
        root: std::path::PathBuf,
        home: std::path::PathBuf,
    ) -> Result<Self, String> {
        let target = tokio::task::spawn_blocking(move || resolve_target(&root, &home))
            .await
            .map_err(|_| "Aux transport unavailable".to_string())??;
        Self::connect(target).await
    }

    pub async fn connect(target: ResolvedAuxTarget) -> Result<Self, String> {
        let client = build_client(target.binding.as_ref()).await?;
        verify_exit(
            &client,
            &target.allowed_ips,
            &["https://checkip.amazonaws.com", "https://icanhazip.com"],
        )
        .await?;
        let secrets = collect_secrets(&target.headers);
        Ok(Self {
            client,
            target,
            secrets,
        })
    }

    pub fn target(&self) -> &ResolvedAuxTarget {
        &self.target
    }

    pub async fn post_json(&self, body: &Value, timeout_ms: u64) -> Result<Value, String> {
        let mut payload = body.clone();
        if self.target.codex_official {
            multicc_cpr::codex_official::body(&mut payload);
        }
        let started = Instant::now();
        match send_raw_once(
            &self.client,
            &self.target.url,
            &self.target.headers,
            &payload,
            &self.target.wire,
            timeout_ms,
            &self.secrets,
        )
        .await
        {
            Ok(v) => Ok(v),
            Err((Some(code), err_msg))
                if payload.get("thinking").is_some()
                    && should_retry_without_thinking(code, &err_msg) =>
            {
                let elapsed = started.elapsed().as_millis() as u64;
                let remaining = timeout_ms.saturating_sub(elapsed);
                if remaining < 300 {
                    return Err(err_msg);
                }
                if let Some(obj) = payload.as_object_mut() {
                    obj.remove("thinking");
                }
                send_raw_once(
                    &self.client,
                    &self.target.url,
                    &self.target.headers,
                    &payload,
                    &self.target.wire,
                    remaining,
                    &self.secrets,
                )
                .await
                .map_err(|(_, e)| e)
            }
            Err((_, err_msg)) => Err(err_msg),
        }
    }
}

async fn build_client(
    binding: Option<&multicc_core::egress_plugin::EgressBinding>,
) -> Result<reqwest::Client, String> {
    if let Some(binding) = binding {
        let mut builder = multicc_core::tls::apply_extra_ca_certs(
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
        );
        let url = crate::egress_runtime::resolve_egress_proxy_url(binding)
            .await
            .map_err(|_| "Aux Provider 专用出口不可用")?;
        let proxy = reqwest::Proxy::all(url).map_err(|_| "Aux Provider 专用出口配置无效")?;
        builder = builder.proxy(proxy);
        builder
            .build()
            .map_err(|_| "Aux transport unavailable".to_string())
    } else {
        direct_client()
    }
}

fn collect_secrets(headers: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    headers
        .iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "authorization" | "x-api-key" | "chatgpt-account-id"
            )
        })
        .map(|(_, v)| v.strip_prefix("Bearer ").unwrap_or(v).to_owned())
        .filter(|v| !v.is_empty())
        .collect()
}

struct Request {
    binding: Option<multicc_core::egress_plugin::EgressBinding>,
    allowed_ips: Vec<String>,
    url: String,
    headers: std::collections::BTreeMap<String, String>,
    body: Value,
}
fn prepare(home: &Path, a: &AuxProvider, model: &str, job: &Value) -> Result<Request, String> {
    // Dedicated egress cannot silently fall back to a direct connection.
    let binding = multicc_core::egress_plugin::parse_egress_binding(a.record.get("egressBinding"))
        .map_err(|_| "Aux Provider 专用出口配置无效")?;
    let prompt = &job["prompt"];
    let system = &job["systemPrompt"];
    let max_tokens = job["meta"]["maxTokens"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or(128000);
    let disable_thinking = job["meta"]["disableThinking"].as_bool().unwrap_or(false);
    let temperature = job["meta"]["temperature"]
        .as_f64()
        .filter(|t| t.is_finite() && (0.0..=2.0).contains(t));
    let mut headers = std::collections::BTreeMap::new();
    let mut body = match a.wire.as_str() {
        "messages" => {
            let mut b = json!({"model":model,"max_tokens":max_tokens,"messages":[{"role":"user","content":prompt}]});
            if multicc_core::js::serde::truthy(system) {
                b["system"] = system.clone();
            }
            if disable_thinking {
                b["thinking"] = json!({"type": "disabled"});
            }
            if let Some(temp) = temperature {
                b["temperature"] = json!(temp);
            }
            b
        }
        "responses" => {
            json!({"model":model,"input":[{"role":"user","content":[{"type":"input_text","text":prompt}]}],"instructions":text(system),"stream":true})
        }
        "chat_completions" => {
            let mut m = vec![];
            if multicc_core::js::serde::truthy(system) {
                m.push(json!({"role":"system","content":system}));
            }
            m.push(json!({"role":"user","content":prompt}));
            let mut b = json!({"model":model,"max_tokens":max_tokens,"messages":m});
            if let Some(temp) = temperature {
                b["temperature"] = json!(temp);
            }
            b
        }
        _ => return Err("不支持的 Aux wire API".into()),
    };
    let account_id = text(&a.config["officialAccount"]["id"]);
    if !account_id.is_empty() && !account::valid_account(account_id) {
        return Err("官方账号标识无效".into());
    }
    let url = if a.wire == "messages" {
        let env = &a.config["env"];
        headers.insert("anthropic-version".into(), "2023-06-01".into());
        let base = if a.official {
            let now = chrono::Utc::now().timestamp_millis();
            let token = if account_id.is_empty() {
                std::fs::read_to_string(account::cli_credentials_file(home))
                    .ok()
                    .and_then(|s| account::global_claude_token(&provider_credentials::cli(&s), now))
            } else {
                account::peek_claude_token(home, account_id, now)
            }
            .ok_or("Aux Provider 不可用：官方账号未登录")?;
            headers.insert("authorization".into(), format!("Bearer {token}"));
            headers.insert("anthropic-beta".into(), "oauth-2025-04-20".into());
            "https://api.anthropic.com"
        } else {
            if let Some(token) = env["ANTHROPIC_AUTH_TOKEN"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                headers.insert("authorization".into(), format!("Bearer {token}"));
            }
            if let Some(key) = env["ANTHROPIC_API_KEY"].as_str().filter(|s| !s.is_empty()) {
                headers.insert("x-api-key".into(), key.into());
            }
            for &(tier, key) in multicc_core::provider_settings_config::ALIAS_TIER_KEYS {
                if model.eq_ignore_ascii_case(tier) && env[key].is_string() {
                    body["model"] = env[key].clone();
                }
            }
            text(&env["ANTHROPIC_BASE_URL"])
        };
        format!("{}/v1/messages?beta=true", base.trim_end_matches('/'))
    } else if a.official {
        let auth = provider_store::read(&account::codex_auth_file(home, account_id))
            .ok()
            .flatten()
            .unwrap_or_default();
        let cred = provider_credentials::codex_credential(
            &auth,
            chrono::Utc::now().timestamp_millis() as f64,
        );
        if cred["ok"] != true {
            return Err("Aux Provider 不可用：官方账号未登录".into());
        }
        multicc_cpr::codex_official::headers(
            &mut headers,
            text(&cred["accessToken"]),
            text(&cred["accountId"]),
        );
        multicc_cpr::codex_official::body(&mut body);
        "https://chatgpt.com/backend-api/codex/responses".into()
    } else {
        headers.insert(
            "authorization".into(),
            format!("Bearer {}", text(&a.config["auth"]["OPENAI_API_KEY"])),
        );
        let suffix = if a.wire == "responses" {
            "/responses"
        } else {
            "/chat/completions"
        };
        let base = a.base.trim_end_matches('/');
        if base.ends_with(suffix) {
            base.into()
        } else {
            format!("{base}{suffix}")
        }
    };
    let u = url::Url::parse(&url).map_err(|_| "Aux Provider URL 无效")?;
    if !matches!(u.scheme(), "http" | "https") || !u.username().is_empty() || u.password().is_some()
    {
        return Err("Aux Provider URL 无效".into());
    }
    Ok(Request {
        allowed_ips: multicc_core::provider_writes::normalize_egress_ip_allowlist(
            a.record.get("egressIpAllowlist"),
        ),
        url,
        headers,
        body,
        binding,
    })
}
fn message(error: &Value, fallback: &str) -> String {
    let raw = error["error"]["message"]
        .as_str()
        .or(error["message"].as_str())
        .or(error["error"].as_str());
    sanitize_public_text(raw, fallback)
}
fn decode_wire_envelope(wire: &str, sse: bool, data: &str) -> Result<Value, String> {
    let v: Value = if wire == "responses" && sse {
        let mut completed = None;
        let mut streamed_items: Vec<Value> = Vec::new();
        let mut streamed_text = String::new();
        for payload in multicc_core::aux_http::payloads(&multicc_core::js::JsString::from(data)) {
            let data = payload.to_string_lossy();
            let v: Value = serde_json::from_str(&data).map_err(|_| "Invalid Aux response")?;
            match text(&v["type"]) {
                "response.completed" | "response.incomplete" => {
                    if v["response"].is_object() {
                        completed = Some(v["response"].clone());
                    } else if text(&v["type"]) == "response.incomplete" {
                        completed = Some(json!({"status": "incomplete"}));
                    }
                }
                "response.output_item.done" => {
                    if v["item"].is_object() {
                        streamed_items.push(v["item"].clone());
                    }
                }
                "response.output_text.delta" => {
                    if let Some(delta) = v["delta"].as_str() {
                        streamed_text.push_str(delta);
                    }
                }
                "error" | "response.failed" => {
                    let fallback = format!("Aux {}", text(&v["type"]));
                    return Err(if v["response"]["error"].is_object() {
                        message(&v["response"], &fallback)
                    } else {
                        message(&v, &fallback)
                    });
                }
                _ => (),
            }
        }
        let mut env = match completed {
            Some(resp) => resp,
            None if !streamed_items.is_empty() || !streamed_text.is_empty() => {
                json!({"status": "completed"})
            }
            None => return Err("Aux Responses stream disconnected before completion".into()),
        };
        if env["output"]
            .as_array()
            .is_none_or(|arr| arr.is_empty())
            && !streamed_items.is_empty()
        {
            env["output"] = Value::Array(streamed_items);
        }
        if env["output_text"]
            .as_str()
            .is_none_or(|s| s.is_empty())
            && !streamed_text.is_empty()
        {
            env["output_text"] = Value::String(streamed_text);
        }
        env
    } else {
        serde_json::from_str(data).map_err(|_| "Invalid Aux response")?
    };
    if !v["error"].is_null() {
        return Err(message(&v, "Aux response failed"));
    }
    if v["status"].as_str() == Some("failed") {
        return Err(format!("Aux response {}", text(&v["status"])));
    }
    Ok(v)
}

fn parse(wire: &str, sse: bool, data: &str) -> Result<String, String> {
    let v = decode_wire_envelope(wire, sse, data)?;
    if v["status"].as_str() == Some("incomplete") {
        return Err("Aux response incomplete".into());
    }
    let blocks = |v: &Value| v.as_array().cloned().unwrap_or_default();
    let out = match wire {
        "messages" => {
            let text_out = blocks(&v["content"])
                .iter()
                .filter(|b| b["type"] == "text")
                .map(|b| text(&b["text"]))
                .collect::<Vec<_>>()
                .join(" ");
            if text_out.trim().is_empty() {
                if v["stop_reason"].as_str() == Some("max_tokens") {
                    return Err("Aux response truncated at max_tokens before emitting text".into());
                }
                return Err("Aux response contained no text output".into());
            }
            text_out
        }
        "responses" => {
            let text_out = v["output_text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| {
                    blocks(&v["output"])
                        .iter()
                        .flat_map(|i| blocks(&i["content"]))
                        .filter(|b| matches!(b["type"].as_str(), Some("text" | "output_text")))
                        .map(|b| text(&b["text"]).to_owned())
                        .collect()
                });
            if text_out.trim().is_empty() {
                return Err("Aux response contained no text output".into());
            }
            text_out
        }
        _ => {
            let content = &v["choices"][0]["message"]["content"];
            let text_out = content
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| blocks(content).iter().map(|b| text(&b["text"])).collect());
            if text_out.trim().is_empty() {
                if v["choices"][0]["finish_reason"].as_str() == Some("length") {
                    return Err("Aux response truncated at max_tokens before emitting text".into());
                }
                return Err("Aux response contained no text output".into());
            }
            text_out
        }
    };
    Ok(out)
}
async fn observed_ip(client: &reqwest::Client, url: &str) -> Option<String> {
    let mut response = client
        .get(url)
        .timeout(Duration::from_secs(4))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut text = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if text.len() + chunk.len() > 8192 {
            return None;
        }
        text.extend_from_slice(&chunk);
    }
    let ip = std::str::from_utf8(&text).ok()?.trim();
    ip.parse::<std::net::IpAddr>().ok().map(|_| ip.to_owned())
}

pub async fn verify_exit(
    client: &reqwest::Client,
    allowed: &[String],
    urls: &[&str],
) -> Result<(), String> {
    if allowed.is_empty() {
        return Ok(());
    }
    for url in urls {
        if let Some(ip) = observed_ip(client, url).await {
            if allowed.contains(&ip) {
                return Ok(());
            }
            return Err(format!("当前出口 IP（{ip}）不在该 Provider 允许的 IP 列表内，请修改 Provider 的出口 IP 配置，或切换 VPN 后重试"));
        }
    }
    Err("出口 IP 探测失败，暂不能使用该 Provider".into())
}

fn should_retry_without_thinking(status: u16, msg: &str) -> bool {
    if status != 400 && status != 422 {
        return false;
    }
    let lower = msg.to_ascii_lowercase();
    lower.contains("thinking")
        || lower.contains("unknown field")
        || lower.contains("unknown parameter")
        || lower.contains("unrecognized")
        || lower.contains("unsupported")
        || lower.contains("extra inputs")
}

async fn send_raw_once(
    client: &reqwest::Client,
    url: &str,
    headers: &std::collections::BTreeMap<String, String>,
    body: &Value,
    wire: &str,
    timeout: u64,
    secrets: &[String],
) -> Result<Value, (Option<u16>, String)> {
    let mut req = client
        .post(url)
        .timeout(Duration::from_millis(timeout))
        .header("content-type", "application/json")
        .body(body.to_string());
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            (None, "timeout".to_string())
        } else {
            (None, "Aux connection failed".to_string())
        }
    })?;
    let status = res.status();
    let sse = res
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));
    let mut data = vec![];
    while let Some(b) = res.chunk().await.map_err(|e| {
        if e.is_timeout() {
            (None, "timeout".to_string())
        } else {
            (
                None,
                "Aux response disconnected before completion".to_string(),
            )
        }
    })? {
        if data.len() + b.len() > 16 * 1024 * 1024 {
            return Err((None, "Aux response exceeds size limit".to_string()));
        }
        data.extend_from_slice(&b);
    }
    let raw_body = String::from_utf8_lossy(&data);
    let redact = |mut s: String| {
        for secret in secrets {
            s = s.replace(secret, "[REDACTED]");
        }
        s
    };
    if status.as_u16() >= 400 {
        let code = status.as_u16();
        let default = format!("HTTP {code}");
        let msg = match serde_json::from_str::<Value>(&raw_body) {
            Ok(v) => message(&v, &default),
            Err(_) => sanitize_public_text(
                Some(&redact(format!(
                    "{default}: {}",
                    raw_body.chars().take(200).collect::<String>()
                ))),
                &default,
            ),
        };
        return Err((Some(code), redact(msg)));
    }
    decode_wire_envelope(wire, sse, &raw_body).map_err(|e| (None, redact(e)))
}

async fn send_once(
    client: &reqwest::Client,
    url: &str,
    headers: &std::collections::BTreeMap<String, String>,
    body: &Value,
    wire: &str,
    timeout: u64,
    secrets: &[String],
) -> Result<String, (Option<u16>, String)> {
    let mut req = client
        .post(url)
        .timeout(Duration::from_millis(timeout))
        .header("content-type", "application/json")
        .body(body.to_string());
    for (k, v) in headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let mut res = req.send().await.map_err(|e| {
        if e.is_timeout() {
            (None, "timeout".to_string())
        } else {
            (None, "Aux connection failed".to_string())
        }
    })?;
    let status = res.status();
    let sse = res
        .headers()
        .get("content-type")
        .and_then(|h| h.to_str().ok())
        .is_some_and(|s| s.contains("text/event-stream"));
    let mut data = vec![];
    while let Some(b) = res.chunk().await.map_err(|e| {
        if e.is_timeout() {
            (None, "timeout".to_string())
        } else {
            (
                None,
                "Aux response disconnected before completion".to_string(),
            )
        }
    })? {
        if data.len() + b.len() > 16 * 1024 * 1024 {
            return Err((None, "Aux response exceeds size limit".to_string()));
        }
        data.extend_from_slice(&b);
    }
    let raw_body = String::from_utf8_lossy(&data);
    let redact = |mut s: String| {
        for secret in secrets {
            s = s.replace(secret, "[REDACTED]");
        }
        s
    };
    if status.as_u16() >= 400 {
        let code = status.as_u16();
        let default = format!("HTTP {code}");
        let msg = match serde_json::from_str::<Value>(&raw_body) {
            Ok(v) => message(&v, &default),
            Err(_) => sanitize_public_text(
                Some(&redact(format!(
                    "{default}: {}",
                    raw_body.chars().take(200).collect::<String>()
                ))),
                &default,
            ),
        };
        return Err((Some(code), redact(msg)));
    }
    parse(wire, sse, &raw_body)
        .map(&redact)
        .map_err(|e| (None, redact(e)))
}

async fn send(request: Request, wire: &str, timeout: u64) -> Result<String, String> {
    let client = if let Some(binding) = &request.binding {
        let mut builder = multicc_core::tls::apply_extra_ca_certs(
            reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()),
        );
        let url = crate::egress_runtime::resolve_egress_proxy_url(binding)
            .await
            .map_err(|_| "Aux Provider 专用出口不可用")?;
        let proxy = reqwest::Proxy::all(url).map_err(|_| "Aux Provider 专用出口配置无效")?;
        builder = builder.proxy(proxy);
        builder.build().map_err(|_| "Aux transport unavailable")?
    } else {
        direct_client()?
    };
    // Use the resolved provider proxy, before attaching any provider credentials.
    verify_exit(
        &client,
        &request.allowed_ips,
        &["https://checkip.amazonaws.com", "https://icanhazip.com"],
    )
    .await?;
    let secrets: Vec<_> = request
        .headers
        .iter()
        .filter(|(k, _)| {
            matches!(
                k.as_str(),
                "authorization" | "x-api-key" | "chatgpt-account-id"
            )
        })
        .map(|(_, v)| v.strip_prefix("Bearer ").unwrap_or(v).to_owned())
        .filter(|v| !v.is_empty())
        .collect();

    let started = Instant::now();
    match send_once(
        &client,
        &request.url,
        &request.headers,
        &request.body,
        wire,
        timeout,
        &secrets,
    )
    .await
    {
        Ok(out) => Ok(out),
        Err((Some(code), err_msg))
            if request.body.get("thinking").is_some()
                && should_retry_without_thinking(code, &err_msg) =>
        {
            let elapsed = started.elapsed().as_millis() as u64;
            let remaining = timeout.saturating_sub(elapsed);
            if remaining < 300 {
                return Err(err_msg);
            }
            let mut stripped = request.body.clone();
            if let Some(obj) = stripped.as_object_mut() {
                obj.remove("thinking");
            }
            send_once(
                &client,
                &request.url,
                &request.headers,
                &stripped,
                wire,
                remaining,
                &secrets,
            )
            .await
            .map_err(|(_, e)| e)
        }
        Err((_, err_msg)) => Err(err_msg),
    }
}
pub async fn execute(
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    job: Value,
) -> (Value, Result<String, String>) {
    let timeout = job["meta"]["timeout"]
        .as_u64()
        .filter(|n| *n > 0)
        .unwrap_or_else(|| {
            std::env::var("AUX_TIMEOUT_MS")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(90000)
                .max(10000)
        });
    let prepared = tokio::task::spawn_blocking(move || {
        let cfg = config(&root);
        let a = aux_provider(
            &root,
            &home,
            text(&cfg["protocol"]),
            text(&cfg["providerId"]),
        )
        .map_err(|e| format!("Aux Provider 不可用：{e}"));
        let mut meta = json!({"protocol":cfg["protocol"],"wireApi":null});
        let req = a.and_then(|a| {
            meta["wireApi"] = json!(a.wire);
            let model = cfg["model"].as_str().unwrap_or(&a.model);
            if model.is_empty() {
                return Err("Aux Provider 没有可用模型".into());
            }
            meta["model"] = json!(model);
            prepare(&home, &a, model, &job)
        });
        (meta, req)
    })
    .await;
    let Ok((meta, request)) = prepared else {
        return (Value::Null, Err("Aux transport unavailable".into()));
    };
    let result = match request {
        Ok(req) => send(req, text(&meta["wireApi"]), timeout).await,
        Err(e) => Err(e),
    };
    (meta, result)
}

/// 轻量直调 Aux 辅助模型（专为路由任务语义评估等低延迟短输出场景设计）。
/// 不入后台持久队列，强制遵守 `timeout_ms` 上限与 `max_tokens` 输出上限，超时或未配置立即返回错误码。
/// 返回 `(response_text, resolved_model)`，其中 `resolved_model` 为实际生效的 Aux 模型名。
pub async fn execute_quick_with_meta(
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    system_prompt: String,
    prompt: String,
    timeout_ms: u64,
    max_tokens: u64,
) -> Result<(String, Option<String>), String> {
    let clamped_timeout = timeout_ms.clamp(500, 10_000);
    let job = json!({
        "prompt": prompt,
        "systemPrompt": system_prompt,
        "meta": {
            "timeout": clamped_timeout,
            "maxTokens": max_tokens.clamp(64, 4096),
            "disableThinking": true,
            "temperature": 0.0,
        }
    });
    let prepared = tokio::task::spawn_blocking(move || {
        let cfg = config(&root);
        let provider_id = text(&cfg["providerId"]).trim().to_string();
        if provider_id.is_empty() {
            return Err("aux_unconfigured".to_string());
        }
        let a = aux_provider(&root, &home, text(&cfg["protocol"]), &provider_id)
            .map_err(|_| "aux_provider_unavailable".to_string())?;
        let model = cfg["model"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| a.model.trim());
        if model.is_empty() {
            return Err("aux_model_missing".to_string());
        }
        let resolved_model = Some(model.to_string());
        let wire = a.wire.clone();
        let req = prepare(&home, &a, model, &job).map_err(|_| "aux_prepare_failed".to_string())?;
        Ok((wire, req, resolved_model))
    })
    .await
    .map_err(|_| "aux_transport_unavailable".to_string())??;

    let (wire, req, resolved_model) = prepared;
    match tokio::time::timeout(
        Duration::from_millis(clamped_timeout + 150),
        send(req, &wire, clamped_timeout),
    )
    .await
    {
        Ok(Ok(text)) => Ok((text, resolved_model)),
        Ok(Err(err)) if err == "timeout" => Err("aux_timeout".to_string()),
        Ok(Err(_)) => Err("aux_request_failed".to_string()),
        Err(_) => Err("aux_timeout".to_string()),
    }
}

#[allow(dead_code)]
pub async fn execute_quick(
    root: std::path::PathBuf,
    home: std::path::PathBuf,
    system_prompt: String,
    prompt: String,
    timeout_ms: u64,
    max_tokens: u64,
) -> Result<String, String> {
    execute_quick_with_meta(root, home, system_prompt, prompt, timeout_ms, max_tokens)
        .await
        .map(|(text, _)| text)
}

#[cfg(test)]
mod tests {
    use super::{parse, verify_exit};
    use axum::{http::HeaderMap, routing::get, Router};
    use serde_json::{json, Value};

    #[test]
    fn parse_rejects_empty_text_from_thinking_truncation() {
        let truncated = r#"{"content":[{"type":"thinking","thinking":"long reasoning..."}],"stop_reason":"max_tokens"}"#;
        let err = parse("messages", false, truncated).unwrap_err();
        assert!(err.contains("max_tokens"), "unexpected error: {err}");

        let empty_content = r#"{"content":[],"stop_reason":"end_turn"}"#;
        let err2 = parse("messages", false, empty_content).unwrap_err();
        assert!(err2.contains("no text"), "unexpected error: {err2}");

        let with_text = r#"{"content":[{"type":"thinking","thinking":"ok"},{"type":"text","text":"{\"goal\":\"x\"}"}],"stop_reason":"end_turn"}"#;
        assert_eq!(
            parse("messages", false, with_text).unwrap(),
            r#"{"goal":"x"}"#
        );

        let openai_trunc = r#"{"choices":[{"message":{"content":""},"finish_reason":"length"}]}"#;
        let err3 = parse("chat_completions", false, openai_trunc).unwrap_err();
        assert!(err3.contains("max_tokens"), "unexpected error: {err3}");
    }

    #[tokio::test]
    async fn restricted_provider_checks_observed_ip_before_use() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/ip",
            get(|headers: HeaderMap| async move {
                assert!(
                    !headers.contains_key("authorization") && !headers.contains_key("x-api-key")
                );
                "192.0.2.10\n"
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let ip = format!("{origin}/ip");
        let missing = format!("{origin}/missing");
        let allowed = vec!["192.0.2.10".to_string()];
        assert!(verify_exit(&client, &[], &[]).await.is_ok());
        assert!(verify_exit(&client, &allowed, &[&missing, &ip])
            .await
            .is_ok());
        assert!(verify_exit(&client, &["192.0.2.11".into()], &[&ip])
            .await
            .unwrap_err()
            .contains("不在"));
        assert!(verify_exit(&client, &allowed, &[&missing])
            .await
            .unwrap_err()
            .contains("探测失败"));
        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn send_retries_without_thinking_when_upstream_rejects_thinking_param() {
        use axum::{http::StatusCode, routing::post, Json};
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = calls.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().route(
            "/v1/messages",
            post(move |Json(body): Json<Value>| {
                let calls = calls_ref.clone();
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    if body.get("thinking").is_some() {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"message":"unknown parameter: thinking"}})),
                        );
                    }
                    (
                        StatusCode::OK,
                        Json(json!({"content":[{"type":"text","text":"{\"tier\":\"complex\"}"}],"stop_reason":"end_turn"})),
                    )
                }
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let req = super::Request {
            binding: None,
            allowed_ips: vec![],
            url: format!("{origin}/v1/messages"),
            headers: std::collections::BTreeMap::new(),
            body: json!({
                "model": "deepseek-v4-flash",
                "max_tokens": 512,
                "thinking": {"type": "disabled"},
                "temperature": 0.0,
                "messages": [{"role": "user", "content": "hi"}]
            }),
        };
        let out = super::send(req, "messages", 5000).await.unwrap();
        assert_eq!(out, r#"{"tier":"complex"}"#);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
        let _ = server.await;
    }
}
