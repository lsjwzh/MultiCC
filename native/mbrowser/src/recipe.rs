use crate::cli::{camel, command_args};
use crate::error::{MbError, MbResult};
use crate::paths;
use crate::snapshot::{self, FrameInput};
use chrono::{SecondsFormat, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

fn recipe_name_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9._-]{1,64}$").unwrap())
}

fn var_placeholder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{\{\s*([A-Za-z0-9_.-]+)\s*\}\}").unwrap())
}

pub fn validate_recipe_name(name: &str) -> MbResult<&str> {
    if !recipe_name_re().is_match(name)
        || name == "."
        || name == ".."
        || name.contains("..")
    {
        return Err(MbError::usage(format!(
            "invalid recipe name {:?}: must match [A-Za-z0-9._-]{{1,64}} without path traversal",
            name
        )));
    }
    Ok(name)
}

pub fn recipes_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("MBROWSER_RECIPES_DIR") {
        let trimmed = dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    let base = std::env::var("MULTICC_DATA_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths::home_dir().join(".multicc"));
    base.join("mbrowser").join("recipes")
}

pub fn recipe_path_in(dir: &Path, name: &str) -> MbResult<PathBuf> {
    validate_recipe_name(name)?;
    Ok(dir.join(format!("{name}.json")))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_pattern: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub steps: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SemanticAnchor {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub exact: bool,
    #[serde(default)]
    pub nth: usize,
}

impl SemanticAnchor {
    pub fn is_valid(&self) -> bool {
        let has_role = self.role.as_deref().is_some_and(|s| !s.trim().is_empty());
        let has_name = self.name.as_deref().is_some_and(|s| !s.trim().is_empty());
        has_role || has_name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnchorMatch {
    pub backend_dom_node_id: i64,
    pub role: String,
    pub name: String,
    pub frame_id: Option<String>,
    pub exact_match: bool,
}

/// Match a semantic anchor against AX tree nodes.
/// Role is matched case-insensitively; name prefers exact matches first,
/// then falls back to case-insensitive substring matching when `!anchor.exact`.
pub fn match_anchor_in_ax_nodes(nodes: &[Value], anchor: &SemanticAnchor) -> Option<AnchorMatch> {
    if !anchor.is_valid() {
        return None;
    }
    let wanted_role = anchor
        .role
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let wanted_name = anchor
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut exact_matches: Vec<AnchorMatch> = Vec::new();
    let mut ci_exact_matches: Vec<AnchorMatch> = Vec::new();
    let mut sub_matches: Vec<AnchorMatch> = Vec::new();

    for node in nodes {
        if node.get("ignored") == Some(&Value::Bool(true)) {
            continue;
        }
        let Some(bid) = node.get("backendDOMNodeId").and_then(Value::as_i64) else {
            continue;
        };
        let role = snapshot::role_of(node);
        let name = snapshot::name_of(node);
        let frame_id = node
            .get("frameId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        if let Some(wr) = wanted_role {
            if !role.eq_ignore_ascii_case(wr) {
                continue;
            }
        }

        match wanted_name {
            None => {
                exact_matches.push(AnchorMatch {
                    backend_dom_node_id: bid,
                    role,
                    name,
                    frame_id,
                    exact_match: true,
                });
            }
            Some(wn) => {
                if name == wn {
                    exact_matches.push(AnchorMatch {
                        backend_dom_node_id: bid,
                        role,
                        name,
                        frame_id,
                        exact_match: true,
                    });
                } else if name.eq_ignore_ascii_case(wn) {
                    ci_exact_matches.push(AnchorMatch {
                        backend_dom_node_id: bid,
                        role,
                        name,
                        frame_id,
                        exact_match: true,
                    });
                } else if !anchor.exact
                    && name.to_lowercase().contains(&wn.to_lowercase())
                {
                    sub_matches.push(AnchorMatch {
                        backend_dom_node_id: bid,
                        role,
                        name,
                        frame_id,
                        exact_match: false,
                    });
                }
            }
        }
    }

    if !exact_matches.is_empty() {
        return exact_matches.get(anchor.nth).cloned();
    }
    if !ci_exact_matches.is_empty() {
        return ci_exact_matches.get(anchor.nth).cloned();
    }
    if !sub_matches.is_empty() {
        return sub_matches.get(anchor.nth).cloned();
    }
    None
}

pub fn match_anchor_across_frames(
    main_nodes: &[Value],
    frames: &[FrameInput],
    anchor: &SemanticAnchor,
) -> Option<AnchorMatch> {
    if let Some(m) = match_anchor_in_ax_nodes(main_nodes, anchor) {
        return Some(m);
    }
    for frame in frames {
        if let Some(m) = match_anchor_in_ax_nodes(&frame.nodes, anchor) {
            return Some(m);
        }
    }
    None
}

pub fn save_recipe_in(
    dir: &Path,
    name: &str,
    steps: Vec<Value>,
    description: Option<String>,
    url_pattern: Option<String>,
) -> MbResult<Value> {
    validate_recipe_name(name)?;
    if steps.is_empty() {
        return Err(MbError::usage("recipe steps array cannot be empty"));
    }
    // Validate every step shape eagerly
    for (idx, step) in steps.iter().enumerate() {
        normalize_step(step).map_err(|e| {
            MbError::usage(format!("invalid recipe step at index {idx}: {}", e.message))
        })?;
    }

    let path = recipe_path_in(dir, name)?;
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    let created_at = load_recipe_in(dir, name)
        .ok()
        .map(|r| r.created_at)
        .unwrap_or_else(|| now.clone());

    let recipe = Recipe {
        name: name.to_string(),
        description,
        url_pattern,
        created_at,
        updated_at: now,
        steps,
    };
    let val = serde_json::to_value(&recipe)
        .map_err(|e| MbError::new("io", format!("serialize recipe: {e}")))?;
    paths::write_json(&path, &val)?;
    Ok(json!({
        "ok": true,
        "name": recipe.name,
        "path": path.to_string_lossy(),
        "steps": recipe.steps.len(),
        "updatedAt": recipe.updated_at,
    }))
}

pub fn load_recipe_in(dir: &Path, name: &str) -> MbResult<Recipe> {
    let path = recipe_path_in(dir, name)?;
    if !path.exists() {
        return Err(MbError::new(
            "not_found",
            format!("recipe `{name}` not found"),
        ));
    }
    let raw = fs::read_to_string(&path)
        .map_err(|e| MbError::new("io", format!("read recipe {}: {e}", path.display())))?;
    serde_json::from_str::<Recipe>(&raw)
        .map_err(|e| MbError::new("io", format!("invalid recipe JSON {}: {e}", path.display())))
}

pub fn list_recipes_in(dir: &Path) -> MbResult<Value> {
    let mut entries: Vec<Value> = Vec::new();
    if dir.exists() {
        let rd = fs::read_dir(dir)
            .map_err(|e| MbError::new("io", format!("read recipes dir {}: {e}", dir.display())))?;
        for item in rd.flatten() {
            let p = item.path();
            if p.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&p) {
                if let Ok(rec) = serde_json::from_str::<Recipe>(&raw) {
                    entries.push(json!({
                        "name": rec.name,
                        "description": rec.description,
                        "urlPattern": rec.url_pattern,
                        "steps": rec.steps.len(),
                        "updatedAt": rec.updated_at,
                    }));
                }
            }
        }
    }
    entries.sort_by(|a, b| {
        let an = a.get("name").and_then(Value::as_str).unwrap_or("");
        let bn = b.get("name").and_then(Value::as_str).unwrap_or("");
        an.cmp(bn)
    });
    let count = entries.len();
    Ok(json!({
        "ok": true,
        "dir": dir.to_string_lossy(),
        "count": count,
        "recipes": entries,
    }))
}

pub fn delete_recipe_in(dir: &Path, name: &str) -> MbResult<Value> {
    let path = recipe_path_in(dir, name)?;
    if !path.exists() {
        return Err(MbError::new(
            "not_found",
            format!("recipe `{name}` not found"),
        ));
    }
    fs::remove_file(&path)
        .map_err(|e| MbError::new("io", format!("delete recipe {}: {e}", path.display())))?;
    Ok(json!({
        "ok": true,
        "deleted": name,
    }))
}

pub fn parse_var_assignments(raw: &[String]) -> MbResult<HashMap<String, String>> {
    let mut map = HashMap::new();
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            return Err(MbError::usage(format!(
                "invalid --var `{item}`: expected KEY=VALUE"
            )));
        };
        let key = k.trim();
        if key.is_empty() {
            return Err(MbError::usage(format!(
                "invalid --var `{item}`: key cannot be empty"
            )));
        }
        map.insert(key.to_string(), v.to_string());
    }
    Ok(map)
}

pub fn substitute_vars(
    value: &Value,
    vars: &HashMap<String, String>,
    strict: bool,
) -> MbResult<Value> {
    match value {
        Value::String(s) => {
            let mut missing: Option<String> = None;
            let replaced = var_placeholder_re().replace_all(s, |caps: &regex::Captures| {
                let key = caps.get(1).map(|m| m.as_str()).unwrap_or("");
                if let Some(v) = vars.get(key) {
                    v.clone()
                } else {
                    if strict && missing.is_none() {
                        missing = Some(key.to_string());
                    }
                    caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
                }
            });
            if let Some(m) = missing {
                return Err(MbError::usage(format!(
                    "missing required recipe variable `{{{{{m}}}}}` (pass --var {m}=VALUE)"
                )));
            }
            Ok(Value::String(replaced.into_owned()))
        }
        Value::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(substitute_vars(item, vars, strict)?);
            }
            Ok(Value::Array(out))
        }
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), substitute_vars(v, vars, strict)?);
            }
            Ok(Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

#[derive(Debug, Clone)]
pub struct NormalizedStep {
    pub cmd: String,
    pub args: Value,
    pub anchor: Option<SemanticAnchor>,
}

/// Normalize a batch or recipe step object into `(cmd, args_json, optional_anchor)`.
/// Supports both canonical `{ "cmd": "click", "args": [...], "flags": {...} }`
/// and ergonomic shorthand `{ "cmd": "click", "target": "@e1" }`,
/// `{ "cmd": "fill-secret", "target": "@e3", "secret": "MY_2FA", "totp": true, "clear": true }`, etc.
pub fn normalize_step(step: &Value) -> MbResult<NormalizedStep> {
    let obj = step
        .as_object()
        .ok_or_else(|| MbError::usage("each step must be a JSON object"))?;
    let cmd = obj
        .get("cmd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| MbError::usage("step is missing non-empty string field `cmd`"))?
        .to_string();

    if matches!(cmd.as_str(), "batch" | "recipe" | "recipe-run") {
        return Err(MbError::usage(format!(
            "nested `{cmd}` step is not allowed inside batch/recipe"
        )));
    }

    let mut merged = Map::new();

    // 1. Apply `args` if provided (either string array mapped via command_args, or object)
    if let Some(raw_args) = obj.get("args") {
        match raw_args {
            Value::Array(arr) => {
                let strs: Vec<String> = arr
                    .iter()
                    .map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .collect();
                if let Value::Object(mapped) = command_args(&cmd, &strs) {
                    for (k, v) in mapped {
                        if !v.is_null() {
                            merged.insert(k, v);
                        }
                    }
                }
            }
            Value::Object(map) => {
                for (k, v) in map {
                    merged.insert(camel(k), v.clone());
                }
            }
            _ => {
                return Err(MbError::usage(
                    "step `args` must be an array or an object",
                ));
            }
        }
    }

    // 2. Apply `flags` object if provided
    if let Some(flags_val) = obj.get("flags") {
        let flags_obj = flags_val
            .as_object()
            .ok_or_else(|| MbError::usage("step `flags` must be an object"))?;
        for (k, v) in flags_obj {
            merged.insert(camel(k), v.clone());
        }
    }

    // 3. Apply ergonomic shorthand keys directly on step object
    let mut anchor: Option<SemanticAnchor> = None;
    for (k, v) in obj {
        if matches!(k.as_str(), "cmd" | "args" | "flags") {
            continue;
        }
        if k == "anchor" {
            let parsed_anchor: SemanticAnchor = serde_json::from_value(v.clone())
                .map_err(|e| MbError::usage(format!("invalid step `anchor`: {e}")))?;
            if !parsed_anchor.is_valid() {
                return Err(MbError::usage(
                    "step `anchor` must specify at least `role` or `name`",
                ));
            }
            anchor = Some(parsed_anchor);
            continue;
        }
        let ck = camel(k);
        if ck == "target" && !matches!(cmd.as_str(), "tab" | "close") {
            merged.insert("ref".to_string(), v.clone());
        } else if ck == "secretName" && cmd == "fill-secret" {
            merged.insert("secret".to_string(), v.clone());
        } else if ck == "totp" && cmd == "fill-secret" {
            if !v.is_boolean() {
                return Err(MbError::usage(
                    "fill-secret step `totp` field must be a boolean",
                ));
            }
            merged.insert("totp".to_string(), v.clone());
        } else {
            merged.insert(ck, v.clone());
        }
    }

    // Map `xy: [x, y]` if present in flags or step
    if let Some(arr) = merged.get("xy").and_then(Value::as_array).cloned() {
        if arr.len() == 2 {
            merged.insert("x".into(), arr[0].clone());
            merged.insert("y".into(), arr[1].clone());
        }
    }

    Ok(NormalizedStep {
        cmd,
        args: Value::Object(merged),
        anchor,
    })
}

pub fn step_uses_element_ref(cmd: &str) -> bool {
    matches!(
        cmd,
        "click" | "type" | "select" | "hover" | "scroll" | "upload" | "fill-secret" | "text" | "screenshot"
    )
}
