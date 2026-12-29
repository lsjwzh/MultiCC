//! Dedicated Aux-backed local skill advisor for virtual employees.
//!
//! Scans all real local skills (MultiCC bundled + CLI agent skills + project skills),
//! asks the configured Aux model to select relevant skills with reasons, strictly
//! intersects the result with the real scanned inventory (zero hallucinated or
//! hardcoded skills), and falls back to lightweight lexical relevance scoring when
//! Aux is unavailable.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use axum::body::Body;
use axum::http::Response;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::app::{
    agent_resources, aux_transport,
    express::{self, RequestCtx},
    now_ms, App,
};

const ADVISOR_TIMEOUT_MS: u64 = 9_500;
const ADVISOR_MAX_TOKENS: u64 = 1024;
const CACHE_TTL_MS: i64 = 5 * 60 * 1000;
const MAX_CACHE_ENTRIES: usize = 64;
const MAX_RECOMMENDED: usize = 8;
const MAX_DESC_CHARS: usize = 120;

const SYSTEM_PROMPT: &str = r#"你是 MultiCC 虚拟员工技能配置顾问。
你会收到一位虚拟员工的岗位信息，以及本机当前真实已安装的技能列表（包含 MultiCC 内置技能和各 CLI Agent 技能）。
请只从提供的本地技能列表中挑选最适合该岗位的技能，绝不要编造列表里不存在的技能名。

输出严格为 JSON 对象（不要输出任何额外解释或 Markdown 围栏）：
{
  "recommended": [
    { "name": "精确技能名", "tier": "core" 或 "optional", "reason": "一句话说明为什么该岗位需要它（25字以内）" }
  ],
  "summary": "一句话总结推荐思路（40字以内）"
}

规则：
1. 只挑选确实相关的技能，core 最多 5 个，总数最多 8 个；如果岗位信息空白或没有明显匹配的技能，recommended 返回空数组 []。
2. 如果指定了固定 CLI，优先选择该 CLI 可用或 bundled/shared 技能；若某高相关技能仅在其他 CLI 下可用，可在 reason 末尾简注需同步。
3. name 必须与输入列表中的 name 字段逐字符一致。"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalSkillEntry {
    pub name: String,
    pub description: String,
    pub layer: String,
    pub providers: Vec<String>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    expires_at: i64,
    payload: Value,
}

static ADVISOR_CACHE: LazyLock<Mutex<HashMap<String, CacheEntry>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn clip_chars(text: &str, max_chars: usize) -> String {
    let trimmed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= max_chars {
        return trimmed;
    }
    let mut out: String = trimmed.chars().take(max_chars).collect();
    out.push('…');
    out
}

fn layer_rank(layer: &str) -> u8 {
    match layer {
        "project" => 0,
        "user" => 1,
        "bundled" => 2,
        "cli" => 3,
        _ => 4,
    }
}

pub(crate) fn dedupe_skills(raw: &Value) -> Vec<LocalSkillEntry> {
    let rows = raw
        .get("skills")
        .and_then(Value::as_array)
        .or_else(|| raw.as_array());
    let Some(rows) = rows else {
        return Vec::new();
    };
    let mut by_name: BTreeMap<String, LocalSkillEntry> = BTreeMap::new();
    for item in rows {
        let Some(name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let desc = item
            .get("description")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let layer = item
            .get("layer")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("user");
        let provider = item
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());

        by_name
            .entry(name.to_string())
            .and_modify(|entry| {
                if entry.description.is_empty() && !desc.is_empty() {
                    entry.description = desc.to_string();
                }
                if layer_rank(layer) < layer_rank(&entry.layer) {
                    entry.layer = layer.to_string();
                }
                if let Some(p) = provider {
                    if !entry.providers.iter().any(|existing| existing == p) {
                        entry.providers.push(p.to_string());
                    }
                }
            })
            .or_insert_with(|| LocalSkillEntry {
                name: name.to_string(),
                description: desc.to_string(),
                layer: layer.to_string(),
                providers: provider.map(|p| vec![p.to_string()]).unwrap_or_default(),
            });
    }
    for entry in by_name.values_mut() {
        entry.providers.sort();
    }
    by_name.into_values().collect()
}

fn cache_key(
    name: &str,
    title: &str,
    department: &str,
    role_prompt: &str,
    cli: &str,
    skills: &[LocalSkillEntry],
) -> String {
    let mut hasher = Sha256::new();
    for part in [name, title, department, role_prompt, cli] {
        hasher.update(part.trim().as_bytes());
        hasher.update([0u8]);
    }
    for sk in skills {
        hasher.update(sk.name.as_bytes());
        hasher.update([1u8]);
        hasher.update(sk.layer.as_bytes());
        hasher.update([1u8]);
        hasher.update(sk.description.as_bytes());
        hasher.update([0u8]);
    }
    format!("{:x}", hasher.finalize())
}

fn build_user_prompt(
    name: &str,
    title: &str,
    department: &str,
    role_prompt: &str,
    cli: &str,
    skills: &[LocalSkillEntry],
) -> String {
    let mut out = String::new();
    out.push_str("【虚拟员工信息】\n");
    if !name.is_empty() {
        out.push_str(&format!("- 名称: {name}\n"));
    }
    if !title.is_empty() {
        out.push_str(&format!("- 头衔: {title}\n"));
    }
    if !department.is_empty() {
        out.push_str(&format!("- 部门: {department}\n"));
    }
    if !cli.is_empty() {
        out.push_str(&format!("- 固定 CLI: {cli}\n"));
    } else {
        out.push_str("- 运行模式: 全局智能（跨 CLI）\n");
    }
    if !role_prompt.is_empty() {
        out.push_str(&format!("- 工作指令: {}\n", clip_chars(role_prompt, 800)));
    }
    out.push_str(&format!(
        "\n【本机已安装技能清单（共 {} 项）】\n",
        skills.len()
    ));
    for sk in skills {
        let prov = if sk.providers.is_empty() {
            sk.layer.clone()
        } else {
            format!("{}:{}", sk.layer, sk.providers.join("/"))
        };
        let desc = clip_chars(&sk.description, MAX_DESC_CHARS);
        if desc.is_empty() {
            out.push_str(&format!("- {} [{}]\n", sk.name, prov));
        } else {
            out.push_str(&format!("- {} [{}] — {}\n", sk.name, prov, desc));
        }
    }
    out
}

fn extract_json_object(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        if v.is_object() {
            return Some(v);
        }
    }
    let start = trimmed.find('{')?;
    let end = trimmed.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&trimmed[start..=end])
        .ok()
        .filter(Value::is_object)
}

pub(crate) fn parse_advisor_json(
    raw: &str,
    catalog: &[LocalSkillEntry],
    limit: usize,
) -> Option<(Vec<Value>, String)> {
    let parsed = extract_json_object(raw)?;
    let by_name: HashMap<&str, &LocalSkillEntry> =
        catalog.iter().map(|s| (s.name.as_str(), s)).collect();
    let items = parsed.get("recommended").and_then(Value::as_array)?;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for item in items {
        let Some(name) = item.get("name").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Some(real) = by_name.get(name) else {
            continue;
        };
        if !seen.insert(real.name.clone()) {
            continue;
        }
        let tier = match item.get("tier").and_then(Value::as_str) {
            Some("optional") => "optional",
            _ => "core",
        };
        let reason = item
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        out.push(json!({
            "name": real.name,
            "tier": tier,
            "reason": clip_chars(reason, 80),
            "layer": real.layer,
            "providers": real.providers,
            "description": clip_chars(&real.description, MAX_DESC_CHARS),
        }));
        if out.len() >= limit {
            break;
        }
    }
    let summary = parsed
        .get("summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    Some((out, summary))
}

fn extract_query_tokens(corpus: &str) -> Vec<String> {
    let lower = corpus.to_lowercase();
    let mut tokens = Vec::new();
    let mut seen = HashSet::new();
    let mut ascii_buf = String::new();
    let mut cjk_chars: Vec<char> = Vec::new();

    let flush_ascii = |buf: &mut String, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if buf.len() >= 2 && seen.insert(buf.clone()) {
            out.push(buf.clone());
        }
        buf.clear();
    };
    let flush_cjk = |chars: &mut Vec<char>, out: &mut Vec<String>, seen: &mut HashSet<String>| {
        if chars.len() >= 2 {
            for win in chars.windows(2) {
                let gram: String = win.iter().collect();
                if seen.insert(gram.clone()) {
                    out.push(gram);
                }
            }
        }
        chars.clear();
    };

    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
            flush_cjk(&mut cjk_chars, &mut tokens, &mut seen);
            ascii_buf.push(ch);
        } else if ('\u{4e00}'..='\u{9fff}').contains(&ch) {
            flush_ascii(&mut ascii_buf, &mut tokens, &mut seen);
            cjk_chars.push(ch);
        } else {
            flush_ascii(&mut ascii_buf, &mut tokens, &mut seen);
            flush_cjk(&mut cjk_chars, &mut tokens, &mut seen);
        }
    }
    flush_ascii(&mut ascii_buf, &mut tokens, &mut seen);
    flush_cjk(&mut cjk_chars, &mut tokens, &mut seen);
    tokens
}

pub(crate) fn local_fallback_recommend(
    catalog: &[LocalSkillEntry],
    name: &str,
    title: &str,
    department: &str,
    role_prompt: &str,
    cli: &str,
    limit: usize,
) -> (Vec<Value>, String) {
    let corpus = [name, title, department, role_prompt]
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if corpus.is_empty() || catalog.is_empty() {
        return (Vec::new(), String::new());
    }
    let tokens = extract_query_tokens(&corpus);
    if tokens.is_empty() {
        return (Vec::new(), String::new());
    }
    let cli_family = cli.trim().trim_end_matches("-exp");
    let mut scored: Vec<(i32, &LocalSkillEntry, Vec<String>)> = Vec::new();
    for sk in catalog {
        let name_low = sk.name.to_lowercase();
        let desc_low = sk.description.to_lowercase();
        let mut score: i32 = 0;
        let mut hits: Vec<String> = Vec::new();
        for tok in &tokens {
            if name_low.contains(tok.as_str()) {
                score += 4;
                if hits.len() < 3 {
                    hits.push(tok.clone());
                }
            } else if desc_low.contains(tok.as_str()) {
                score += 2;
                if hits.len() < 3 {
                    hits.push(tok.clone());
                }
            }
        }
        if score > 0 {
            if !cli_family.is_empty()
                && (sk.layer == "bundled"
                    || sk
                        .providers
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(cli_family)))
            {
                score += 1;
            }
            scored.push((score, sk, hits));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    let out: Vec<Value> = scored
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(idx, (_, sk, hits))| {
            let tier = if idx < 5 { "core" } else { "optional" };
            let reason = if hits.is_empty() {
                String::new()
            } else {
                format!("匹配关键词：{}", hits.join(" / "))
            };
            json!({
                "name": sk.name,
                "tier": tier,
                "reason": reason,
                "layer": sk.layer,
                "providers": sk.providers,
                "description": clip_chars(&sk.description, MAX_DESC_CHARS),
            })
        })
        .collect();
    let summary = if out.is_empty() {
        String::new()
    } else {
        format!("已按本地技能名称与说明相关性匹配 {} 项", out.len())
    };
    (out, summary)
}

pub async fn handle(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let title = body
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let department = body
        .get("department")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let role_prompt = body
        .get("rolePrompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let cli = body
        .get("cli")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let limit = body
        .get("limit")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(1, MAX_RECOMMENDED))
        .unwrap_or(MAX_RECOMMENDED);

    let raw_skills = match agent_resources::scan_installed_skills(app) {
        Ok(v) => v,
        Err(err) => {
            return express::json(
                ctx,
                500,
                &json!({ "ok": false, "error": err }),
                &[("Cache-Control", "no-store")],
            );
        }
    };
    let catalog = dedupe_skills(&raw_skills);
    let total_installed = catalog.len();
    if catalog.is_empty() {
        return express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "source": "local",
                "cached": false,
                "totalInstalled": 0,
                "recommended": [],
                "summary": "",
            }),
            &[("Cache-Control", "no-store")],
        );
    }

    let has_role_input =
        !name.is_empty() || !title.is_empty() || !department.is_empty() || !role_prompt.is_empty();
    if !has_role_input {
        return express::json(
            ctx,
            200,
            &json!({
                "ok": true,
                "source": "local",
                "cached": false,
                "totalInstalled": total_installed,
                "recommended": [],
                "summary": "",
            }),
            &[("Cache-Control", "no-store")],
        );
    }

    let key = cache_key(&name, &title, &department, &role_prompt, &cli, &catalog);
    let now = now_ms();
    if let Ok(mut cache) = ADVISOR_CACHE.lock() {
        if let Some(entry) = cache.get(&key) {
            if entry.expires_at > now {
                let mut hit = entry.payload.clone();
                hit["cached"] = json!(true);
                return express::json(ctx, 200, &hit, &[("Cache-Control", "no-store")]);
            }
        }
        cache.retain(|_, v| v.expires_at > now);
    }

    let user_prompt = build_user_prompt(&name, &title, &department, &role_prompt, &cli, &catalog);
    let aux_reply = aux_transport::execute_quick_with_meta(
        app.data_root.clone(),
        app.home_dir.clone(),
        SYSTEM_PROMPT.to_string(),
        user_prompt,
        ADVISOR_TIMEOUT_MS,
        ADVISOR_MAX_TOKENS,
    )
    .await;

    let payload = match aux_reply {
        Ok((raw_text, model)) => match parse_advisor_json(&raw_text, &catalog, limit) {
            Some((recommended, summary)) => json!({
                "ok": true,
                "source": "aux",
                "model": model,
                "cached": false,
                "totalInstalled": total_installed,
                "recommended": recommended,
                "summary": summary,
            }),
            None => {
                let (recommended, summary) = local_fallback_recommend(
                    &catalog,
                    &name,
                    &title,
                    &department,
                    &role_prompt,
                    &cli,
                    limit,
                );
                json!({
                    "ok": true,
                    "source": "local",
                    "fallbackReason": "aux_parse_failed",
                    "cached": false,
                    "totalInstalled": total_installed,
                    "recommended": recommended,
                    "summary": summary,
                })
            }
        },
        Err(err_code) => {
            let (recommended, summary) = local_fallback_recommend(
                &catalog,
                &name,
                &title,
                &department,
                &role_prompt,
                &cli,
                limit,
            );
            json!({
                "ok": true,
                "source": "local",
                "fallbackReason": err_code,
                "cached": false,
                "totalInstalled": total_installed,
                "recommended": recommended,
                "summary": summary,
            })
        }
    };

    if let Ok(mut cache) = ADVISOR_CACHE.lock() {
        if cache.len() >= MAX_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(
            key,
            CacheEntry {
                expires_at: now + CACHE_TTL_MS,
                payload: payload.clone(),
            },
        );
    }
    express::json(ctx, 200, &payload, &[("Cache-Control", "no-store")])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_catalog() -> Vec<LocalSkillEntry> {
        dedupe_skills(&json!({
            "skills": [
                { "name": "multicc-artifact", "provider": "claude", "layer": "bundled", "description": "发布临时网页与前端 Demo 预览" },
                { "name": "multicc-artifact", "provider": "codex", "layer": "bundled", "description": "" },
                { "name": "multicc-browser", "provider": "claude", "layer": "bundled", "description": "浏览器自动化与页面交互验证" },
                { "name": "lark-doc", "provider": "codex", "layer": "user", "description": "飞书文档读写与汇报整理" }
            ]
        }))
    }

    #[test]
    fn dedupe_merges_providers_and_preserves_description() {
        let list = sample_catalog();
        assert_eq!(list.len(), 3);
        let art = list.iter().find(|s| s.name == "multicc-artifact").unwrap();
        assert_eq!(art.providers, vec!["claude", "codex"]);
        assert_eq!(art.layer, "bundled");
        assert!(art.description.contains("Demo"));
    }

    #[test]
    fn parse_advisor_json_filters_hallucinations_and_enriches_real_skills() {
        let catalog = sample_catalog();
        let raw = r#"```json
        {
          "recommended": [
            { "name": "multicc-artifact", "tier": "core", "reason": "发布前端交互预览" },
            { "name": "fake-nonexistent-skill", "tier": "core", "reason": "幻觉技能" },
            { "name": "lark-doc", "tier": "optional", "reason": "沉淀方案文档" }
          ],
          "summary": "优先覆盖前端预览与文档协同"
        }
        ```"#;
        let (items, summary) = parse_advisor_json(raw, &catalog, 8).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "multicc-artifact");
        assert_eq!(items[0]["tier"], "core");
        assert_eq!(items[0]["layer"], "bundled");
        assert_eq!(items[1]["name"], "lark-doc");
        assert_eq!(items[1]["tier"], "optional");
        assert_eq!(summary, "优先覆盖前端预览与文档协同");
    }

    #[test]
    fn local_fallback_uses_real_catalog_and_never_hardcodes_when_empty() {
        let catalog = sample_catalog();
        let (empty, _) = local_fallback_recommend(&catalog, "", "", "", "", "", 5);
        assert!(empty.is_empty());

        let (matched, _) = local_fallback_recommend(
            &catalog,
            "前端助手",
            "前端工程师",
            "",
            "负责页面交互与 Demo 预览",
            "claude",
            5,
        );
        assert!(!matched.is_empty());
        assert_eq!(matched[0]["name"], "multicc-artifact");
    }
}
