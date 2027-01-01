//! Account isolation, vendor provider home materialization, and DSH profile
//! bootstrapping for non-Claude/Codex native chat CLIs.
use multicc_core::{
    agy_accounts::{self, ResolvedAgyAccount},
    agy_stream, cli_capability,
    js::{self, JsString, JsValue as V},
    opencode_context, provider_attempt_identity, provider_catalog, provider_catalog_snapshot,
    provider_registry, provider_routing,
};
use serde_json::{json, Map, Value};
use std::{
    fs,
    path::{Path, PathBuf},
};

const DSH_PROFILE: &str = "multicc";
const DSH_VERSION: u32 = 3;
const DSH_MANIFEST: &str = r#"{
  "name": "multicc",
  "version": "1.0.0",
  "private": true,
  "dsh": {
    "profile": {
      "bundles": [
        "@deepseek-ai/dsh-base",
        "@deepseek-ai/dsh-headless"
      ]
    }
  }
}
"#;
const DSH_PATCH: &str = "# multicc chat runner over dsh: disables the shipped one-shot headless\n\
# runners and mounts our streaming resume-capable runner instead.\n\
- id: headless-runner\n  disabled: true\n- id: headless-startup\n  disabled: true\n\
- insert:\n    - id: multicc-runner\n      name: multicc-dsh-runner\n";

const PI_ROUTER_EXTENSION: &str = r#"// Pi has no native MCP support. Expose MultiCC's stdio router (`multicc-gateway router-mcp`)
// as native Pi extension tools; never touch ~/.pi/agent or write capability tokens to disk.
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';

export function createRouterClient(command, script) {
  let child = null;
  let nextId = 1;
  const pending = new Map();

  function failAll(error) {
    for (const entry of pending.values()) entry.reject(error);
    pending.clear();
  }

  function ensureChild() {
    if (child) return child;
    child = spawn(command, [script], {
      stdio: ['pipe', 'pipe', 'ignore'],
      env: process.env,
    });
    const rl = createInterface({ input: child.stdout, crlfDelay: Infinity });
    rl.on('line', (line) => {
      const trimmed = line.trim();
      if (!trimmed.startsWith('{')) return;
      let msg;
      try { msg = JSON.parse(trimmed); } catch { return; }
      if (msg.id == null) return;
      const entry = pending.get(String(msg.id));
      if (!entry) return;
      pending.delete(String(msg.id));
      if (msg.error) {
        entry.reject(new Error(msg.error.message || JSON.stringify(msg.error)));
      } else {
        entry.resolve(msg.result ?? {});
      }
    });
    child.on('error', (err) => { failAll(err); child = null; });
    child.on('exit', (code, signal) => {
      failAll(new Error(`MultiCC router exited (${code ?? signal ?? 'closed'})`));
      child = null;
    });
    return child;
  }

  function write(payload) {
    const proc = ensureChild();
    proc.stdin.write(`${JSON.stringify(payload)}\n`);
  }

  function request(method, params = {}, options = {}) {
    const id = nextId++;
    return new Promise((resolve, reject) => {
      const onAbort = () => {
        if (!pending.has(String(id))) return;
        pending.delete(String(id));
        try { write({ jsonrpc: '2.0', method: 'notifications/cancelled', params: { requestId: id } }); } catch {}
        reject(new Error('MultiCC router request aborted'));
      };
      if (options.signal?.aborted) {
        reject(new Error('MultiCC router request aborted'));
        return;
      }
      options.signal?.addEventListener('abort', onAbort, { once: true });
      pending.set(String(id), {
        resolve: (value) => { options.signal?.removeEventListener('abort', onAbort); resolve(value); },
        reject: (err) => { options.signal?.removeEventListener('abort', onAbort); reject(err); },
      });
      try {
        write({ jsonrpc: '2.0', id, method, params });
      } catch (err) {
        pending.delete(String(id));
        options.signal?.removeEventListener('abort', onAbort);
        reject(err);
      }
    });
  }

  return {
    async initialize() {
      await request('initialize', {
        protocolVersion: '2025-06-18',
        capabilities: {},
        clientInfo: { name: 'multicc-pi-extension', version: '1.0.0' },
      });
      write({ jsonrpc: '2.0', method: 'notifications/initialized', params: {} });
      return request('tools/list', {});
    },
    request,
    close() {
      failAll(new Error('MultiCC router client closed'));
      if (child) {
        try { child.stdin.end(); } catch {}
        try { child.kill(); } catch {}
        child = null;
      }
    },
  };
}

export default function multiccRouterExtension(pi) {
  pi.registerFlag('multicc-router-node', { description: 'MultiCC router executable', type: 'string' });
  pi.registerFlag('multicc-router-script', { description: 'MultiCC router subcommand', type: 'string' });
  let client;
  pi.on('session_start', async () => {
    client?.close();
    if (!process.env.MULTICC_BASE_URL || !process.env.MULTICC_ROUTER_CAPABILITY) return;
    const command = pi.getFlag('multicc-router-node') || process.env.MULTICC_GATEWAY_BIN;
    const script = pi.getFlag('multicc-router-script') || 'router-mcp';
    if (!command) return;
    client = createRouterClient(command, script);
    try {
      const listing = await client.initialize();
      for (const tool of listing.tools || []) {
        pi.registerTool({
          name: `mcp__multicc_router__${tool.name}`,
          label: tool.title || tool.name,
          description: tool.description || tool.name,
          parameters: tool.inputSchema || { type: 'object', properties: {} },
          async execute(_toolCallId, args, signal) {
            const result = await client.request('tools/call', { name: tool.name, arguments: args }, { signal });
            const content = (result.content || []).map((item) => {
              if (item.type === 'text' || item.type === 'image') return item;
              return { type: 'text', text: item.resource?.text || item.uri || JSON.stringify(item) };
            });
            if (result.isError) {
              throw new Error(content.filter((item) => item.type === 'text').map((item) => item.text).join('\n') || 'MultiCC tool failed');
            }
            return { content, details: result.structuredContent || {} };
          },
        });
      }
    } catch (error) {
      client.close();
      throw error;
    }
  });
  pi.on('session_shutdown', () => {
    client?.close();
    client = undefined;
  });
}
"#;

#[derive(Clone, Debug)]
pub struct VendorProviderPlan {
    pub id: String,
    pub name: String,
    pub model: Option<String>,
    pub revision: String,
    pub env: Vec<(String, String)>,
    pub redactions: Vec<String>,
}

pub struct PreparedAccount {
    pub set: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub redactions: Vec<String>,
    pub agy_account_key: Option<String>,
    pub agy_local_home: Option<PathBuf>,
}

#[allow(clippy::derivable_impls)]
// spelled out to document the defaults; values match the derived ones
impl Default for PreparedAccount {
    fn default() -> Self {
        Self {
            set: Vec::new(),
            unset: Vec::new(),
            redactions: Vec::new(),
            agy_account_key: None,
            agy_local_home: None,
        }
    }
}

pub fn supports_vendor_provider(cli: &str) -> bool {
    matches!(
        cli_capability::name_of(cli).as_str(),
        "opencode" | "zcode" | "kimi" | "grok" | "dsh" | "builtin"
    )
}

pub fn prepare_vendor_provider_for_candidate(
    data_root: &Path,
    home: &Path,
    cli: &str,
    record: &V,
    provider_id: &str,
    auto_model: Option<&str>,
) -> Result<Option<VendorProviderPlan>, String> {
    let lane = cli_capability::name_of(cli);
    if !supports_vendor_provider(&lane) {
        return Ok(None);
    }
    if lane == "builtin" {
        if provider_registry::NativeProviderLine::parse(provider_id).is_some() {
            return Err("请选择内置 AI 执行器下的本机线路".into());
        }
        let requested_model = auto_model
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| super::super::optional_text(record, "model"));
        let (name, target) =
            if multicc_cli_relay::builtin_routes::use_local(data_root, home, provider_id)? {
                multicc_cli_relay::builtin_routes::resolve(
                    data_root,
                    home,
                    provider_id,
                    requested_model.as_deref(),
                )?
            } else {
                let rows = provider_catalog::list(data_root, home, "")
                    .map_err(|()| "provider_lookup_failed".to_owned())?;
                let row = rows
                    .iter()
                    .find(|row| row["id"].as_str() == Some(provider_id))
                    .ok_or("provider_not_found")?;
                let name = row["name"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(provider_id)
                    .to_owned();
                let target = multicc_cli_relay::aux_transport::resolve_target_for_provider(
                    data_root,
                    home,
                    provider_id,
                    None,
                    requested_model.as_deref(),
                )?;
                (name, target)
            };
        let redactions = multicc_cli_relay::aux_transport::collect_target_secrets(&target);
        let revision = provider_attempt_identity::provider_revision(&JsString::from_rust_str(
            &format!("builtin:aux:{provider_id}:{}:{}", target.url, target.model),
        ));
        return Ok(Some(VendorProviderPlan {
            id: provider_id.to_owned(),
            name,
            model: Some(target.model.clone()),
            revision,
            env: vec![
                ("MULTICC_AUX_PROVIDER_ID".into(), provider_id.to_owned()),
                ("MULTICC_AUX_PROTOCOL".into(), target.protocol),
                ("MULTICC_AUX_MODEL".into(), target.model),
            ],
            redactions,
        }));
    }
    if provider_catalog::is_official_provider_id(&lane, Some(&json!(provider_id)))
        || provider_catalog::is_official_provider_id("claude", Some(&json!(provider_id)))
        || provider_catalog::is_official_provider_id("codex", Some(&json!(provider_id)))
        || provider_registry::NativeProviderLine::parse(provider_id).is_some()
    {
        return Ok(None);
    }
    let rows = provider_catalog::list(data_root, home, "")
        .map_err(|()| "provider_lookup_failed".to_owned())?;
    let Some(row) = rows
        .iter()
        .find(|row| row["id"].as_str() == Some(provider_id))
    else {
        return Err("provider_not_found".into());
    };
    let summary = provider_catalog_snapshot::summarize(home, row).map_err(|err| err.to_owned())?;
    let facts = provider_registry::ProviderCliFacts {
        app_type: row["appType"].as_str().map(str::to_owned),
        virtual_truthy: row["virtual"].is_object() || summary["isVirtual"] == true,
        api_format: summary["apiFormat"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        protocol: summary["protocol"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned),
        base_url_truthy: summary["baseUrl"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty()),
        has_token_truthy: summary["hasToken"] == true,
    };
    if !provider_registry::provider_supports_cli(Some(&facts), Some(&lane)) {
        return Err("provider_protocol_unavailable".into());
    }
    let mut record_json = js::to_serde(record);
    if let Some(model) = auto_model.map(str::trim).filter(|s| !s.is_empty()) {
        record_json["model"] = json!(model);
    }
    let vendor_root = home.join(".multicc").join(format!("{lane}-homes"));
    let built = provider_routing::vendor::build(
        &lane,
        row,
        &summary,
        &record_json,
        &vendor_root,
        |model| Ok(opencode_context::resolve_limit(&Value::Null, model)),
    )?;
    let mut env = Vec::new();
    let mut redactions = Vec::new();
    if let Some(map) = built["env"].as_object() {
        for (k, v) in map {
            if let Some(val) = v.as_str() {
                env.push((k.clone(), val.to_owned()));
                if (k.contains("KEY") || k.contains("TOKEN") || k == "OPENCODE_CONFIG_CONTENT")
                    && !val.is_empty()
                {
                    redactions.push(val.to_owned());
                    if k == "OPENCODE_CONFIG_CONTENT" {
                        if let Ok(parsed) = serde_json::from_str::<Value>(val) {
                            if let Some(providers) = parsed["provider"].as_object() {
                                for entry in providers.values() {
                                    for secret_key in ["apiKey", "authToken"] {
                                        if let Some(secret) = entry["options"][secret_key]
                                            .as_str()
                                            .filter(|s| !s.is_empty())
                                        {
                                            redactions.push(secret.to_owned());
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    let model = built["qualifiedModel"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            auto_model
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        })
        .or_else(|| super::super::optional_text(record, "model"));
    let name = built["providerName"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or(provider_id)
        .to_owned();
    let base = summary["baseUrl"].as_str().unwrap_or("");
    let revision =
        provider_attempt_identity::provider_revision(&JsString::from_rust_str(&format!(
            "{lane}:vendor:{provider_id}:{base}:{}",
            model.as_deref().unwrap_or("")
        )));
    Ok(Some(VendorProviderPlan {
        id: provider_id.to_owned(),
        name,
        model,
        revision,
        env,
        redactions,
    }))
}

// Match agy_catalog's model-cache key to the resolved launch target. Reading
// active.json again here could pick another account after a routing decision.
fn agy_model_key(account: Option<&ResolvedAgyAccount>) -> Result<String, &'static str> {
    match account {
        Some(ResolvedAgyAccount::Remote { id, .. }) => Ok(id.clone()),
        Some(ResolvedAgyAccount::Local { home, .. }) => home
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".home"))
            .map(str::to_owned)
            .ok_or("无法识别反重力账号目录"),
        None => Ok("__default__".into()),
    }
}

pub async fn prepare_cli_account(
    home: &Path,
    cli: &str,
    account_id: Option<&str>,
    existing_vendor_env: &[(String, String)],
) -> Result<PreparedAccount, String> {
    let lane = cli_capability::name_of(cli);
    let mut out = PreparedAccount::default();
    match lane.as_str() {
        "agy" => {
            let home_owned = home.to_path_buf();
            let account_owned = account_id.map(ToOwned::to_owned);
            let resolved = tokio::task::spawn_blocking(move || {
                agy_accounts::resolve_account(&home_owned, account_owned.as_deref())
            })
            .await
            .map_err(|err| err.to_string())??;
            out.agy_account_key = Some(agy_model_key(resolved.as_ref())?);
            out.unset.push("MULTICC_AGY_REMOTE_ACCOUNT_JSON".into());
            out.unset.push("MULTICC_AGY_EGRESS_JSON".into());
            match resolved {
                Some(ResolvedAgyAccount::Local {
                    home: acct_home,
                    egress_binding,
                }) => {
                    let iso = agy_accounts::account_isolation_env(&acct_home);
                    out.set.extend(iso.set);
                    out.unset.extend(iso.unset);
                    if let Some(binding) = egress_binding {
                        out.set.push((
                            "MULTICC_AGY_EGRESS_JSON".into(),
                            binding.to_value().to_string(),
                        ));
                    }
                    out.agy_local_home = Some(acct_home);
                }
                Some(ResolvedAgyAccount::Remote { remote, .. }) => {
                    if let Some(token) =
                        remote.relay_auth_token.as_deref().filter(|s| !s.is_empty())
                    {
                        out.redactions.push(token.to_owned());
                    }
                    let serialized =
                        serde_json::to_string(&*remote).map_err(|err| err.to_string())?;
                    out.redactions.push(serialized.clone());
                    out.set
                        .push(("MULTICC_AGY_REMOTE_ACCOUNT_JSON".into(), serialized));
                }
                None => {
                    out.agy_local_home = Some(home.to_path_buf());
                }
            }
        }
        "codebuddy" => {
            let home_owned = home.to_path_buf();
            let account_owned = account_id.map(ToOwned::to_owned);
            let resolved = tokio::task::spawn_blocking(move || {
                multicc_core::codebuddy_accounts::resolve_account(
                    &home_owned,
                    account_owned.as_deref(),
                )
            })
            .await
            .map_err(|err| err.to_string())??;
            if let Some(resolved) = resolved {
                let env = multicc_core::codebuddy_accounts::account_env(&resolved);
                out.set.extend(env.set);
                out.unset.extend(env.unset);
                out.redactions.extend(env.redactions);
            }
        }
        "opencode" | "commandcode" => {
            let Some(id) = account_id.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(out);
            };
            let key = crate::read_cli_key(home, &lane, id).await?;
            let Some(key) = key else {
                let label = super::super::store::display_name(&lane);
                return Err(format!(
                    "所选 {label} 账户已不存在或缺少 API Key，请在运行配置里重新选择账户"
                ));
            };
            out.redactions.push(key.clone());
            if lane == "commandcode" {
                out.set.push(("COMMAND_CODE_API_KEY".into(), key));
            } else {
                out.set.push(("MULTICC_OPENCODE_ACCOUNT_KEY".into(), key));
                let existing = existing_vendor_env
                    .iter()
                    .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
                    .map(|(_, v)| v.as_str());
                let merged = merge_opencode_account_config(existing);
                out.set.push(("OPENCODE_CONFIG_CONTENT".into(), merged));
            }
        }
        _ => {}
    }
    Ok(out)
}

fn merge_opencode_account_config(existing_raw: Option<&str>) -> String {
    let mut root = existing_raw
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|val| val.as_object().cloned())
        .unwrap_or_default();
    let mut providers = root
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for name in ["opencode", "opencode-go", "opencodego"] {
        let mut entry = providers
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut options = entry
            .get("options")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        options.insert("apiKey".into(), json!("{env:MULTICC_OPENCODE_ACCOUNT_KEY}"));
        entry.insert("options".into(), Value::Object(options));
        providers.insert(name.into(), Value::Object(entry));
    }
    root.insert("provider".into(), Value::Object(providers));
    Value::Object(root).to_string()
}

pub fn configure_agy_router_mcp(target_home: &Path) {
    let Ok(gateway) = std::env::current_exe() else {
        return;
    };
    let gw = gateway.to_string_lossy();
    let _ = agy_stream::ensure_router_mcp(target_home, &gw, crate::router_mcp::COMMAND);
}

pub fn claude_like_mcp_config() -> Option<String> {
    let spec = crate::cli_relay_bridge::RouterMcpSpec::native().ok()?;
    let mut servers = Map::new();
    servers.insert("multicc_router".into(), spec.stdio_config());
    Some(json!({"mcpServers": servers}).to_string())
}

pub fn ensure_pi_router_extension(home: &Path) -> Result<PathBuf, String> {
    let path = home
        .join(".multicc")
        .join("runtime")
        .join("pi-router-extension.mjs");
    write_if_changed(&path, PI_ROUTER_EXTENSION)?;
    Ok(path)
}

pub fn ensure_dsh_profile(home: &Path, data_root: &Path) -> Result<(), String> {
    let dir = home.join(".dsh").join("profiles").join(DSH_PROFILE);
    let stamp = dir.join(".multicc-profile-version");
    let dest = dir.join("node_modules").join("multicc-dsh-runner");
    let stamp_changed = write_if_changed(&stamp, &format!("{DSH_VERSION}\n"))?;
    let manifest_changed = write_if_changed(&dir.join("package.json"), DSH_MANIFEST)?;
    let patch_changed = write_if_changed(&dir.join("cordis.patch.yml"), DSH_PATCH)?;
    let _ = write_if_changed(&dir.join("pnpm-workspace.yaml"), "packages:\n  - .\n")?;
    let _ = write_if_changed(&dir.join("cordis.yml"), "[]\n")?;
    if stamp_changed || manifest_changed || patch_changed || !dest.join("package.json").is_file() {
        let source = find_dsh_runner_source(data_root)
            .ok_or_else(|| "找不到 vendor/dsh-runner，无法初始化 DSH profile".to_owned())?;
        copy_dir_recursive(&source, &dest)?;
    }
    Ok(())
}

fn find_dsh_runner_source(data_root: &Path) -> Option<PathBuf> {
    let direct = data_root.join("vendor").join("dsh-runner");
    if direct.join("package.json").is_file() {
        return Some(direct);
    }
    if let Ok(exe) = std::env::current_exe() {
        for ancestor in exe.ancestors() {
            let candidate = ancestor.join("vendor").join("dsh-runner");
            if candidate.join("package.json").is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn write_if_changed(path: &Path, contents: &str) -> Result<bool, String> {
    if fs::read_to_string(path).ok().as_deref() == Some(contents) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(path, contents).map_err(|err| err.to_string())?;
    Ok(true)
}

fn copy_dir_recursive(src: &Path, dest: &Path) -> Result<(), String> {
    fs::create_dir_all(dest).map_err(|err| err.to_string())?;
    for entry in fs::read_dir(src).map_err(|err| err.to_string())? {
        let entry = entry.map_err(|err| err.to_string())?;
        let file_type = entry.file_type().map_err(|err| err.to_string())?;
        let from = entry.path();
        let to = dest.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|err| err.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn vendor_provider_plan_preserves_raw_credentials_for_all_vendor_clis() {
        let dir = std::env::temp_dir().join(format!(
            "multicc-vendor-plan-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        fs::create_dir_all(&dir).unwrap();
        let providers = json!({
            "providers": [
                {
                    "id": "prov-anth",
                    "appType": "claude",
                    "name": "Anthropic BYOK",
                    "settingsConfig": {
                        "env": {
                            "ANTHROPIC_BASE_URL": "https://byok.example.invalid/anthropic",
                            "ANTHROPIC_AUTH_TOKEN": "sk-anth-secret-1234",
                            "ANTHROPIC_MODEL": "claude-sonnet-4-5"
                        }
                    }
                },
                {
                    "id": "prov-oai",
                    "appType": "codex",
                    "name": "OpenAI BYOK",
                    "settingsConfig": {
                        "auth": { "OPENAI_API_KEY": "sk-oai-secret-5678" },
                        "proxyTarget": {
                            "baseUrl": "https://oai.example.invalid/v1",
                            "originalBaseUrl": "https://oai.example.invalid/v1",
                            "apiKey": "sk-oai-secret-5678"
                        },
                        "config": "model = \"gpt-6.2-sol\"\nbase_url = \"https://oai.example.invalid/v1\"\n"
                    }
                }
            ]
        });
        fs::write(dir.join("providers.json"), providers.to_string()).unwrap();

        let rec_dsh =
            js::from_serde(&json!({"id": "s-dsh", "cli": "dsh", "provider": "prov-anth"}));
        let dsh =
            prepare_vendor_provider_for_candidate(&dir, &dir, "dsh", &rec_dsh, "prov-anth", None)
                .unwrap()
                .expect("dsh plan");
        assert!(dsh
            .env
            .iter()
            .any(|(k, v)| k == "DEEPSEEK_API_KEY" && v == "sk-anth-secret-1234"));
        assert!(dsh.redactions.iter().any(|s| s == "sk-anth-secret-1234"));

        let rec_kimi =
            js::from_serde(&json!({"id": "s-kimi", "cli": "kimi", "provider": "prov-oai"}));
        let kimi =
            prepare_vendor_provider_for_candidate(&dir, &dir, "kimi", &rec_kimi, "prov-oai", None)
                .unwrap()
                .expect("kimi plan");
        assert!(kimi
            .env
            .iter()
            .any(|(k, v)| k == "KIMI_API_KEY" && v == "sk-oai-secret-5678"));

        let rec_grok =
            js::from_serde(&json!({"id": "s-grok", "cli": "grok", "provider": "prov-anth"}));
        let grok =
            prepare_vendor_provider_for_candidate(&dir, &dir, "grok", &rec_grok, "prov-anth", None)
                .unwrap()
                .expect("grok plan");
        assert!(grok
            .env
            .iter()
            .any(|(k, v)| k == "MULTICC_GROK_API_KEY" && v == "sk-anth-secret-1234"));

        let rec_oc =
            js::from_serde(&json!({"id": "s-oc", "cli": "opencode", "provider": "prov-anth"}));
        let oc = prepare_vendor_provider_for_candidate(
            &dir,
            &dir,
            "opencode",
            &rec_oc,
            "prov-anth",
            None,
        )
        .unwrap()
        .expect("opencode plan");
        let oc_cfg = oc
            .env
            .iter()
            .find(|(k, _)| k == "OPENCODE_CONFIG_CONTENT")
            .map(|(_, v)| v.as_str())
            .expect("OPENCODE_CONFIG_CONTENT must be populated");
        assert!(oc_cfg.contains("byok.example.invalid"));
        assert!(oc_cfg.contains("sk-anth-secret-1234"));
        assert!(oc.redactions.iter().any(|s| s == "sk-anth-secret-1234"));

        let rec_zc =
            js::from_serde(&json!({"id": "s-zc", "cli": "zcode", "provider": "prov-anth"}));
        let zc =
            prepare_vendor_provider_for_candidate(&dir, &dir, "zcode", &rec_zc, "prov-anth", None)
                .unwrap()
                .expect("zcode plan");
        let zc_home = zc
            .env
            .iter()
            .find(|(k, _)| k == "HOME")
            .map(|(_, v)| v.as_str())
            .expect("zcode isolated HOME");
        let zc_cfg = fs::read_to_string(Path::new(zc_home).join(".zcode/cli/config.json")).unwrap();
        assert!(zc_cfg.contains("sk-anth-secret-1234"));
        assert!(zc_cfg.contains("byok.example.invalid"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn agy_model_key_follows_the_resolved_account() {
        let home = std::env::temp_dir().join(format!(
            "multicc-agy-env-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        let root = agy_accounts::account_root(&home);
        fs::create_dir_all(&root).unwrap();
        let first = "008c8b7ced2cdeb9";
        let second = "119d9c8dfe3defa0";
        for id in [first, second] {
            let row = json!({
                "id": id, "kind": "remote",
                "remote": {"transport": "ssh", "sshTarget": "test@example.invalid", "sshPort": 22}
            });
            fs::write(agy_accounts::meta_file(&home, id).unwrap(), row.to_string()).unwrap();
        }
        let default = prepare_cli_account(&home, "agy", None, &[]).await.unwrap();
        assert_eq!(default.agy_account_key.as_deref(), Some("__default__"));
        fs::write(root.join("active.json"), json!({"id": first}).to_string()).unwrap();
        let active = prepare_cli_account(&home, "agy", None, &[]).await.unwrap();
        let pinned = prepare_cli_account(&home, "agy", Some(second), &[])
            .await
            .unwrap();
        assert_eq!(active.agy_account_key.as_deref(), Some(first));
        assert_eq!(pinned.agy_account_key.as_deref(), Some(second));

        // Avoid initializing the OS credential store for this isolated home.
        let local = ResolvedAgyAccount::Local {
            home: agy_accounts::account_home(&home, second).unwrap(),
            egress_binding: None,
        };
        assert_eq!(agy_model_key(Some(&local)).unwrap(), second);
        fs::remove_dir_all(home).unwrap();
    }

    #[tokio::test]
    async fn prepare_cli_account_isolates_codebuddy_oauth_and_api_key() {
        let home = std::env::temp_dir().join(format!(
            "multicc-cb-env-{}",
            multicc_core::random_id::random_uuid_v4().unwrap()
        ));
        fs::create_dir_all(&home).unwrap();
        let oauth =
            multicc_core::codebuddy_accounts::create_oauth_account(&home, "工作号").unwrap();
        let oauth_id = oauth["id"].as_str().unwrap();
        let key_acct = multicc_core::codebuddy_accounts::create_api_key_account(
            &home,
            "企业 Key",
            "cb-token-isolated-1234",
        )
        .unwrap();
        let key_id = key_acct["id"].as_str().unwrap();

        let p_oauth = prepare_cli_account(&home, "codebuddy", Some(oauth_id), &[])
            .await
            .unwrap();
        assert!(p_oauth
            .set
            .iter()
            .any(|(k, v)| k == "CODEBUDDY_CONFIG_DIR" && v.contains(oauth_id)));
        assert!(p_oauth.unset.iter().any(|k| k == "CODEBUDDY_API_KEY"));

        let p_key = prepare_cli_account(&home, "codebuddy", Some(key_id), &[])
            .await
            .unwrap();
        assert_eq!(
            p_key.set,
            vec![("CODEBUDDY_API_KEY".into(), "cb-token-isolated-1234".into())]
        );
        assert_eq!(p_key.redactions, vec!["cb-token-isolated-1234".to_owned()]);

        let _ = fs::remove_dir_all(&home);
    }
}
