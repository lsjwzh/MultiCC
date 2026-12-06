use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const MAX_TEXT_CHARS: usize = 200;
pub const DEFAULT_MAX_CHARS: usize = 12000;
pub const HARD_MAX_CHARS: usize = 100000;
pub const TRUNCATION_MARKER: &str = "\n[...TRUNCATED — use --interactive or scroll/text]";

pub const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "checkbox",
    "combobox",
    "link",
    "listbox",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "radio",
    "searchbox",
    "slider",
    "spinbutton",
    "switch",
    "tab",
    "textbox",
    "treeitem",
];

pub const CONTENT_ROLES: &[&str] = &[
    "article",
    "cell",
    "columnheader",
    "gridcell",
    "heading",
    "listitem",
    "main",
    "navigation",
    "region",
    "rowheader",
];

pub const DROP_ROLES: &[&str] = &[
    "generic",
    "none",
    "presentation",
    "InlineTextBox",
    "LineBreak",
    "RootWebArea",
];

pub const TEXT_ROLES: &[&str] = &["StaticText", "text"];
pub const VALUE_ROLES: &[&str] = &["textbox", "combobox", "searchbox", "spinbutton", "slider"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefEntry {
    #[serde(rename = "backendDOMNodeId")]
    pub backend_dom_node_id: i64,
    #[serde(rename = "frameId")]
    pub frame_id: Option<String>,
    pub role: String,
    pub name: String,
    pub nth: usize,
}

#[derive(Debug, Clone)]
pub struct FrameInput {
    pub name: String,
    pub url: String,
    pub nodes: Vec<Value>,
    pub cross_origin: bool,
}

#[derive(Debug, Clone)]
pub struct SnapshotOptions {
    pub interactive: bool,
    pub max_chars: Option<usize>,
    pub page: String,
    pub url: String,
    pub tab: Option<String>,
    pub header: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self {
            interactive: false,
            max_chars: None,
            page: String::new(),
            url: String::new(),
            tab: None,
            header: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SnapshotOutput {
    pub text: String,
    pub refs: HashMap<String, RefEntry>,
    pub lines: usize,
    pub truncated: bool,
}

pub fn role_of(node: &Value) -> String {
    match node.get("role") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(map)) => map
            .get("value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

pub fn name_of(node: &Value) -> String {
    let raw = match node.get("name") {
        Some(Value::String(s)) => s.as_str(),
        Some(Value::Object(map)) => map.get("value").and_then(Value::as_str).unwrap_or(""),
        _ => "",
    };
    collapse_ws(raw)
}

pub fn node_value(node: &Value) -> String {
    let val = match node.get("value") {
        Some(Value::Object(map)) => map.get("value"),
        other => other,
    };
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

pub fn property_map(node: &Value) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    if let Some(arr) = node.get("properties").and_then(Value::as_array) {
        for prop in arr {
            if let Some(name) = prop.get("name").and_then(Value::as_str) {
                let v = match prop.get("value") {
                    Some(Value::Object(m)) => m.get("value").cloned().unwrap_or(Value::Null),
                    Some(other) => other.clone(),
                    None => Value::Null,
                };
                out.insert(name.to_string(), v);
            }
        }
    }
    out
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.is_empty() {
                in_ws = true;
            }
        } else {
            if in_ws {
                out.push(' ');
                in_ws = false;
            }
            out.push(ch);
        }
    }
    out
}

pub fn truncate_chars(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_string();
    }
    if limit == 0 {
        return String::new();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('…');
    out
}

fn quote_json(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| format!("\"{s}\""))
}

fn format_prop_val(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => v.to_string(),
    }
}

fn format_line(role: &str, name: &str, ref_id: Option<&str>, node: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !name.is_empty() {
        parts.push(format!(
            "{role} {}",
            quote_json(&truncate_chars(name, MAX_TEXT_CHARS))
        ));
    } else {
        parts.push(role.to_string());
    }
    if let Some(r) = ref_id {
        parts.push(format!("[{r}]"));
    }
    let props = property_map(node);
    if role == "heading" {
        if let Some(lvl) = props.get("level").filter(|v| !v.is_null()) {
            parts.push(format!("[level={}]", format_prop_val(lvl)));
        }
    }
    if VALUE_ROLES.contains(&role) {
        let val = node_value(node);
        if !val.is_empty() {
            parts.push(format!(
                "value={}",
                quote_json(&truncate_chars(&val, MAX_TEXT_CHARS))
            ));
        }
    }
    for key in ["checked", "pressed", "expanded", "selected"] {
        if let Some(v) = props.get(key) {
            if !v.is_null() {
                parts.push(format!("{key}={}", format_prop_val(v)));
            }
        }
    }
    for key in ["required", "disabled", "focused"] {
        if props.get(key) == Some(&Value::Bool(true)) {
            parts.push(key.to_string());
        }
    }
    parts.join(" ")
}

fn node_id_str(node: &Value) -> Option<String> {
    match node.get("nodeId") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn parent_id_str(node: &Value) -> Option<String> {
    match node.get("parentId") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn child_ids(node: &Value) -> Vec<String> {
    node.get("childIds")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

struct RenderedLine {
    depth: usize,
    text: String,
    has_ref: bool,
}

struct Builder {
    lines: Vec<RenderedLine>,
    refs: HashMap<String, RefEntry>,
    ref_seq: usize,
    nth_counts: HashMap<String, usize>,
}

impl Builder {
    fn new() -> Self {
        Self {
            lines: Vec::new(),
            refs: HashMap::new(),
            ref_seq: 0,
            nth_counts: HashMap::new(),
        }
    }

    fn render_tree(&mut self, nodes: &[Value], base_depth: usize) {
        if nodes.is_empty() {
            return;
        }
        let mut by_id: HashMap<String, &Value> = HashMap::with_capacity(nodes.len());
        for node in nodes {
            if let Some(id) = node_id_str(node) {
                by_id.insert(id, node);
            }
        }
        let mut roots: Vec<&Value> = Vec::new();
        for node in nodes {
            let has_parent = parent_id_str(node)
                .map(|p| by_id.contains_key(&p))
                .unwrap_or(false);
            if !has_parent {
                roots.push(node);
            }
        }
        if roots.is_empty() {
            roots.push(&nodes[0]);
        }
        let mut visited: HashSet<String> = HashSet::new();
        for root in roots {
            self.visit(root, base_depth, &by_id, &mut visited);
        }
    }

    fn visit(
        &mut self,
        node: &Value,
        depth: usize,
        by_id: &HashMap<String, &Value>,
        visited: &mut HashSet<String>,
    ) {
        if let Some(id) = node_id_str(node) {
            if !visited.insert(id) {
                return;
            }
        }
        let role = role_of(node);
        let name = name_of(node);
        let ignored = node
            .get("ignored")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        if ignored || DROP_ROLES.contains(&role.as_str()) {
            self.render_children(node, depth, &name, by_id, visited);
            return;
        }

        if TEXT_ROLES.contains(&role.as_str()) {
            if !name.is_empty() {
                self.lines.push(RenderedLine {
                    depth,
                    text: format!(
                        "text {}",
                        quote_json(&truncate_chars(&name, MAX_TEXT_CHARS))
                    ),
                    has_ref: false,
                });
            }
            return;
        }

        let interactive_role = INTERACTIVE_ROLES.contains(&role.as_str());
        let content_role = CONTENT_ROLES.contains(&role.as_str());

        if (!interactive_role && name.is_empty()) || (content_role && name.is_empty()) {
            self.render_children(node, depth, &name, by_id, visited);
            return;
        }

        let mut assigned_ref: Option<String> = None;
        if interactive_role {
            if let Some(backend_id) = node.get("backendDOMNodeId").and_then(Value::as_i64) {
                self.ref_seq += 1;
                let ref_id = format!("e{}", self.ref_seq);
                let nth_key = format!("{role}\0{name}");
                let nth = *self.nth_counts.get(&nth_key).unwrap_or(&0);
                self.nth_counts.insert(nth_key, nth + 1);
                let frame_id = node
                    .get("frameId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                self.refs.insert(
                    ref_id.clone(),
                    RefEntry {
                        backend_dom_node_id: backend_id,
                        frame_id,
                        role: role.clone(),
                        name: name.clone(),
                        nth,
                    },
                );
                assigned_ref = Some(ref_id);
            }
        }

        let line = format_line(&role, &name, assigned_ref.as_deref(), node);
        self.lines.push(RenderedLine {
            depth,
            text: line,
            has_ref: assigned_ref.is_some(),
        });
        self.render_children(node, depth + 1, &name, by_id, visited);
    }

    fn render_children(
        &mut self,
        node: &Value,
        depth: usize,
        parent_name: &str,
        by_id: &HashMap<String, &Value>,
        visited: &mut HashSet<String>,
    ) {
        let mut text_buf: Vec<String> = Vec::new();
        let flush = |buf: &mut Vec<String>, lines: &mut Vec<RenderedLine>| {
            if buf.is_empty() {
                return;
            }
            let joined = collapse_ws(&buf.join(" "));
            buf.clear();
            if !joined.is_empty() && joined != parent_name {
                lines.push(RenderedLine {
                    depth,
                    text: format!(
                        "text {}",
                        quote_json(&truncate_chars(&joined, MAX_TEXT_CHARS))
                    ),
                    has_ref: false,
                });
            }
        };

        for cid in child_ids(node) {
            let Some(&child) = by_id.get(&cid) else {
                continue;
            };
            let crole = role_of(child);
            let cignored = child
                .get("ignored")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !cignored && TEXT_ROLES.contains(&crole.as_str()) {
                let cname = name_of(child);
                if !cname.is_empty() {
                    text_buf.push(cname);
                }
                continue;
            }
            flush(&mut text_buf, &mut self.lines);
            self.visit(child, depth, by_id, visited);
        }
        flush(&mut text_buf, &mut self.lines);
    }
}

pub fn render_snapshot(
    main_nodes: &[Value],
    frames: &[FrameInput],
    options: &SnapshotOptions,
) -> SnapshotOutput {
    let mut builder = Builder::new();
    builder.render_tree(main_nodes, 0);

    for frame in frames {
        let label = if !frame.name.is_empty() {
            format!(
                "iframe {}",
                quote_json(&truncate_chars(&frame.name, MAX_TEXT_CHARS))
            )
        } else {
            "iframe".to_string()
        };
        if !frame.nodes.is_empty() {
            builder.lines.push(RenderedLine {
                depth: 0,
                text: label,
                has_ref: false,
            });
            let before = builder.lines.len();
            builder.render_tree(&frame.nodes, 1);
            if builder.lines.len() == before {
                builder.lines.push(RenderedLine {
                    depth: 1,
                    text: "(no accessible content)".to_string(),
                    has_ref: false,
                });
            }
        } else if frame.cross_origin {
            builder.lines.push(RenderedLine {
                depth: 0,
                text: format!("{label} (cross-origin, not expanded)"),
                has_ref: false,
            });
        }
    }

    let limit = options
        .max_chars
        .unwrap_or(DEFAULT_MAX_CHARS)
        .clamp(200, HARD_MAX_CHARS);

    let out_lines: Vec<String> = if options.interactive {
        builder
            .lines
            .iter()
            .filter(|l| l.has_ref)
            .map(|l| l.text.clone())
            .collect()
    } else {
        let mut lines = Vec::new();
        if options.header {
            let page = if options.page.is_empty() {
                "(untitled)"
            } else {
                options.page.as_str()
            };
            let mut h = format!("page: {page}");
            if !options.url.is_empty() {
                h.push_str(" — ");
                h.push_str(&options.url);
            }
            if let Some(ref t) = options.tab {
                if !t.is_empty() {
                    h.push_str(&format!("  [tab {t}]"));
                }
            }
            lines.push(h);
        }
        for l in &builder.lines {
            let indent = "  ".repeat(l.depth);
            lines.push(format!("{indent}- {}", l.text));
        }
        lines
    };

    let line_count = out_lines.len();
    let full = out_lines.join("\n");
    let char_len = full.chars().count();
    let (text, truncated) = if char_len > limit {
        let head: String = full.chars().take(limit).collect();
        (format!("{head}{TRUNCATION_MARKER}"), true)
    } else {
        (full, false)
    };

    SnapshotOutput {
        text,
        refs: builder.refs,
        lines: line_count,
        truncated,
    }
}
