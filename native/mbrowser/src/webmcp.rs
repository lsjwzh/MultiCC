use crate::error::{MbError, MbResult};
use crate::page_session::PageSession;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeField {
    pub name: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub input_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DeclarativeForm {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub fields: Vec<DeclarativeField>,
}

/// Synthesize a JSON Schema object from declarative HTML WebMCP form controls.
pub fn synthesize_declarative_schema(fields: &[DeclarativeField]) -> Value {
    let mut properties = Map::new();
    let mut required: Vec<String> = Vec::new();
    let mut radio_options: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();

    for f in fields {
        let name = f.name.trim();
        if name.is_empty() {
            continue;
        }
        let itype = f.input_type.trim().to_ascii_lowercase();
        let tag = f.tag.trim().to_ascii_lowercase();
        if matches!(
            itype.as_str(),
            "submit" | "button" | "reset" | "image" | "hidden"
        ) {
            continue;
        }

        if itype == "radio" {
            let entry = radio_options.entry(name.to_string()).or_default();
            for opt in &f.options {
                if !opt.is_empty() && !entry.contains(opt) {
                    entry.push(opt.clone());
                }
            }
        }

        let prop_type = match itype.as_str() {
            "number" | "range" => "number",
            "checkbox" => "boolean",
            _ => "string",
        };

        let mut schema = properties
            .get(name)
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        schema
            .entry("type".to_string())
            .or_insert_with(|| json!(prop_type));

        if let Some(desc) = f
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            schema
                .entry("description".to_string())
                .or_insert_with(|| json!(desc));
        }

        if tag == "select" && !f.options.is_empty() {
            let opts: Vec<Value> = f
                .options
                .iter()
                .filter(|o| !o.is_empty())
                .map(|o| json!(o))
                .collect();
            if !opts.is_empty() {
                schema.insert("enum".to_string(), Value::Array(opts));
            }
        }

        if f.required && !required.iter().any(|r| r == name) {
            required.push(name.to_string());
        }

        properties.insert(name.to_string(), Value::Object(schema));
    }

    for (name, opts) in radio_options {
        if !opts.is_empty() {
            if let Some(obj) = properties.get_mut(&name).and_then(Value::as_object_mut) {
                obj.insert(
                    "enum".to_string(),
                    Value::Array(opts.into_iter().map(Value::String).collect()),
                );
            }
        }
    }

    let mut out = Map::new();
    out.insert("type".to_string(), json!("object"));
    out.insert("properties".to_string(), Value::Object(properties));
    if !required.is_empty() {
        out.insert(
            "required".to_string(),
            Value::Array(required.into_iter().map(Value::String).collect()),
        );
    }
    Value::Object(out)
}

/// JS snippet evaluated via Runtime.evaluate (awaitPromise=true, returnByValue=true)
/// to discover imperative (document.modelContext / navigator.modelContext / MCP-B)
/// and declarative (`form[toolname]`) WebMCP tools.
pub fn discovery_script() -> &'static str {
    r#"(async () => {
  const seen = new Set();
  const tools = [];

  const extractList = async (ctx) => {
    if (!ctx || typeof ctx !== 'object') return [];
    try {
      if (typeof ctx.getTools === 'function') {
        const res = await ctx.getTools();
        if (Array.isArray(res)) return res;
        if (res && Array.isArray(res.tools)) return res.tools;
      }
      if (typeof ctx.listTools === 'function') {
        const res = await ctx.listTools();
        if (Array.isArray(res)) return res;
        if (res && Array.isArray(res.tools)) return res.tools;
      }
      if (ctx.registry && typeof ctx.registry.listTools === 'function') {
        const res = await ctx.registry.listTools();
        if (Array.isArray(res)) return res;
        if (res && Array.isArray(res.tools)) return res.tools;
      }
      const raw = ctx.tools ?? ctx._tools;
      if (Array.isArray(raw)) return raw;
      if (raw && typeof raw.values === 'function') return Array.from(raw.values());
      if (raw && typeof raw[Symbol.iterator] === 'function') return Array.from(raw);
      if (raw && typeof raw === 'object') {
        return Object.entries(raw)
          .map(([k, v]) => (v && typeof v === 'object' ? Object.assign({ name: k }, v) : null))
          .filter(Boolean);
      }
    } catch (_) {}
    return [];
  };

  const contexts = [];
  if (typeof document !== 'undefined' && document.modelContext) contexts.push(document.modelContext);
  if (typeof navigator !== 'undefined' && navigator.modelContext) contexts.push(navigator.modelContext);
  if (typeof window !== 'undefined' && window.__mcpb) contexts.push(window.__mcpb);

  for (const ctx of contexts) {
    const list = await extractList(ctx);
    for (const t of list) {
      if (!t || typeof t !== 'object') continue;
      const name = typeof t.name === 'string' ? t.name.trim() : '';
      if (!name || seen.has(name)) continue;
      seen.add(name);
      const description = typeof t.description === 'string' ? t.description : '';
      const inputSchema =
        (t.inputSchema && typeof t.inputSchema === 'object' && t.inputSchema) ||
        (t.parameters && typeof t.parameters === 'object' && t.parameters) ||
        (t.schema && typeof t.schema === 'object' && t.schema) ||
        { type: 'object', properties: {} };
      const readOnly = Boolean(
        (t.annotations && t.annotations.readOnlyHint) || t.readOnly === true
      );
      tools.push({
        name,
        description,
        source: 'imperative',
        inputSchema,
        readOnly,
      });
    }
  }

  const labelFor = (form, el) => {
    const paramDesc = el.getAttribute('toolparamdescription');
    if (paramDesc && paramDesc.trim()) return paramDesc.trim();
    if (el.id) {
      const escaped = typeof CSS !== 'undefined' && CSS.escape ? CSS.escape(el.id) : el.id;
      const lbl = form.querySelector(`label[for="${escaped}"]`) || document.querySelector(`label[for="${escaped}"]`);
      if (lbl && lbl.textContent && lbl.textContent.trim()) return lbl.textContent.trim();
    }
    const parentLabel = el.closest('label');
    if (parentLabel && parentLabel.textContent && parentLabel.textContent.trim()) {
      return parentLabel.textContent.trim();
    }
    const ph = el.getAttribute('placeholder') || el.getAttribute('aria-label') || '';
    return ph.trim();
  };

  const forms = Array.from(document.querySelectorAll('form[toolname]'));
  for (const form of forms) {
    const name = (form.getAttribute('toolname') || '').trim();
    if (!name || seen.has(name)) continue;
    seen.add(name);
    const description = (
      form.getAttribute('tooldescription') ||
      form.getAttribute('aria-label') ||
      ''
    ).trim();
    const method = (form.getAttribute('method') || 'GET').toUpperCase();
    const action = form.getAttribute('action') || '';
    const properties = {};
    const required = [];
    const radioGroups = {};

    const controls = Array.from(form.querySelectorAll('input, textarea, select'));
    for (const el of controls) {
      if (el.disabled) continue;
      const tag = (el.tagName || '').toLowerCase();
      const type = (el.getAttribute('type') || (tag === 'textarea' ? 'textarea' : tag === 'select' ? 'select' : 'text')).toLowerCase();
      if (type === 'submit' || type === 'button' || type === 'reset' || type === 'image' || type === 'hidden') {
        continue;
      }
      const fieldName = (el.getAttribute('name') || el.id || '').trim();
      if (!fieldName) continue;

      if (type === 'radio') {
        if (!radioGroups[fieldName]) radioGroups[fieldName] = [];
        if (el.value && !radioGroups[fieldName].includes(el.value)) {
          radioGroups[fieldName].push(el.value);
        }
      }

      const propType =
        type === 'number' || type === 'range'
          ? 'number'
          : type === 'checkbox'
          ? 'boolean'
          : 'string';

      const prop = properties[fieldName] || { type: propType };
      const desc = labelFor(form, el);
      if (desc && !prop.description) prop.description = desc;

      if (tag === 'select') {
        const opts = Array.from(el.options || [])
          .map((o) => (o.value !== '' ? o.value : (o.textContent || '').trim()))
          .filter(Boolean);
        if (opts.length) prop.enum = opts;
      }

      if (el.required && !required.includes(fieldName)) {
        required.push(fieldName);
      }
      properties[fieldName] = prop;
    }

    for (const [k, vals] of Object.entries(radioGroups)) {
      if (vals.length && properties[k]) properties[k].enum = vals;
    }

    const inputSchema = { type: 'object', properties };
    if (required.length) inputSchema.required = required;

    tools.push({
      name,
      description,
      source: 'declarative',
      method,
      action,
      inputSchema,
      readOnly: false,
    });
  }

  return {
    url: location.href,
    tools,
  };
})()"#
}

/// JS snippet that checks whether a named tool is declared read-only.
pub fn tool_readonly_check_script(name: &str) -> String {
    let name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(async () => {{
  const target = {name_json};
  const contexts = [];
  if (typeof document !== 'undefined' && document.modelContext) contexts.push(document.modelContext);
  if (typeof navigator !== 'undefined' && navigator.modelContext) contexts.push(navigator.modelContext);
  if (typeof window !== 'undefined' && window.__mcpb) contexts.push(window.__mcpb);
  for (const ctx of contexts) {{
    let list = [];
    try {{
      if (typeof ctx.getTools === 'function') list = await ctx.getTools();
      else if (typeof ctx.listTools === 'function') list = await ctx.listTools();
      else if (Array.isArray(ctx.tools)) list = ctx.tools;
      else if (ctx.tools && typeof ctx.tools.values === 'function') list = Array.from(ctx.tools.values());
      if (list && Array.isArray(list.tools)) list = list.tools;
    }} catch (_) {{}}
    if (Array.isArray(list)) {{
      const found = list.find((t) => t && t.name === target);
      if (found) {{
        return Boolean((found.annotations && found.annotations.readOnlyHint) || found.readOnly === true);
      }}
    }}
  }}
  return false;
}})()"#
    )
}

/// JS snippet to invoke either an imperative WebMCP tool or a declarative `form[toolname]`.
pub fn call_tool_script(name: &str, input: &Value) -> String {
    let name_json = serde_json::to_string(name).unwrap_or_else(|_| "\"\"".to_string());
    let input_json = serde_json::to_string(input).unwrap_or_else(|_| "{}".to_string());
    format!(
        r#"(async () => {{
  const toolName = {name_json};
  const input = {input_json};

  const getToolList = async (ctx) => {{
    if (!ctx || typeof ctx !== 'object') return [];
    try {{
      if (typeof ctx.getTools === 'function') {{
        const r = await ctx.getTools();
        return Array.isArray(r) ? r : (r && Array.isArray(r.tools) ? r.tools : []);
      }}
      if (typeof ctx.listTools === 'function') {{
        const r = await ctx.listTools();
        return Array.isArray(r) ? r : (r && Array.isArray(r.tools) ? r.tools : []);
      }}
      const raw = ctx.tools ?? ctx._tools;
      if (Array.isArray(raw)) return raw;
      if (raw && typeof raw.values === 'function') return Array.from(raw.values());
      if (raw && typeof raw[Symbol.iterator] === 'function') return Array.from(raw);
      if (raw && typeof raw === 'object') {{
        return Object.entries(raw)
          .map(([k, v]) => (v && typeof v === 'object' ? Object.assign({{ name: k }}, v) : null))
          .filter(Boolean);
      }}
    }} catch (_) {{}}
    return [];
  }};

  const contexts = [];
  if (typeof document !== 'undefined' && document.modelContext) contexts.push(document.modelContext);
  if (typeof navigator !== 'undefined' && navigator.modelContext) contexts.push(navigator.modelContext);
  if (typeof window !== 'undefined' && window.__mcpb) contexts.push(window.__mcpb);

  for (const ctx of contexts) {{
    const list = await getToolList(ctx);
    const matched = list.find((t) => t && t.name === toolName);
    if (matched) {{
      if (typeof ctx.callTool === 'function') {{
        const res = await ctx.callTool(toolName, input);
        return {{ ok: true, tool: toolName, source: 'imperative', result: res ?? null }};
      }}
      const fn = matched.execute || matched.handler || matched.run;
      if (typeof fn === 'function') {{
        const res = await fn.call(matched, input);
        return {{ ok: true, tool: toolName, source: 'imperative', result: res ?? null }};
      }}
    }}
  }}

  for (const ctx of contexts) {{
    if (ctx && typeof ctx.callTool === 'function') {{
      const list = await getToolList(ctx);
      if (list.length === 0) {{
        try {{
          const res = await ctx.callTool(toolName, input);
          return {{ ok: true, tool: toolName, source: 'imperative', result: res ?? null }};
        }} catch (_) {{}}
      }}
    }}
  }}

  const forms = Array.from(document.querySelectorAll('form[toolname]'));
  const form = forms.find((f) => (f.getAttribute('toolname') || '').trim() === toolName);
  if (form) {{
    const fieldsFilled = [];
    const data = input && typeof input === 'object' && !Array.isArray(input) ? input : {{}};
    const setNativeValue = (el, val) => {{
      const tag = (el.tagName || '').toUpperCase();
      const proto = tag === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
      const desc = Object.getOwnPropertyDescriptor(proto, 'value');
      if (desc && desc.set) desc.set.call(el, val);
      else el.value = val;
    }};

    for (const [k, v] of Object.entries(data)) {{
      const controls = Array.from(form.querySelectorAll('input, textarea, select')).filter(
        (el) => (el.getAttribute('name') || el.id) === k && !el.disabled
      );
      if (!controls.length) continue;
      let filled = false;
      for (const el of controls) {{
        const tag = (el.tagName || '').toLowerCase();
        const type = (el.getAttribute('type') || '').toLowerCase();
        if (type === 'checkbox') {{
          el.checked = Boolean(v);
          el.dispatchEvent(new Event('input', {{ bubbles: true }}));
          el.dispatchEvent(new Event('change', {{ bubbles: true }}));
          filled = true;
        }} else if (type === 'radio') {{
          if (el.value === String(v)) {{
            el.checked = true;
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            filled = true;
          }}
        }} else if (tag === 'select') {{
          const wanted = String(v);
          const opts = Array.from(el.options || []);
          let idx = opts.findIndex((o) => o.value === wanted);
          if (idx < 0) idx = opts.findIndex((o) => (o.textContent || '').trim() === wanted);
          if (idx >= 0) {{
            el.selectedIndex = idx;
            opts[idx].selected = true;
            el.dispatchEvent(new Event('input', {{ bubbles: true }}));
            el.dispatchEvent(new Event('change', {{ bubbles: true }}));
            filled = true;
          }}
        }} else {{
          setNativeValue(el, v == null ? '' : String(v));
          el.dispatchEvent(new Event('input', {{ bubbles: true }}));
          el.dispatchEvent(new Event('change', {{ bubbles: true }}));
          filled = true;
        }}
      }}
      if (filled) fieldsFilled.push(k);
    }}

    if (typeof form.requestSubmit === 'function') {{
      form.requestSubmit();
    }} else {{
      form.submit();
    }}
    return {{
      ok: true,
      tool: toolName,
      source: 'declarative',
      submitted: true,
      fieldsFilled,
    }};
  }}

  return {{ ok: false, notFound: true, tool: toolName }};
}})()"#
    )
}

async fn eval_js_value(
    session: &PageSession,
    expression: &str,
    timeout_ms: u64,
) -> MbResult<Value> {
    let res = session
        .send(
            "Runtime.evaluate",
            json!({
                "expression": expression,
                "returnByValue": true,
                "awaitPromise": true,
                "userGesture": true,
            }),
            timeout_ms,
        )
        .await?;
    if let Some(ex) = res.get("exceptionDetails") {
        let msg = ex
            .get("exception")
            .and_then(|e| e.get("description"))
            .or_else(|| ex.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("WebMCP JS exception");
        return Err(MbError::new("js_error", msg));
    }
    Ok(res
        .get("result")
        .and_then(|r| r.get("value"))
        .cloned()
        .unwrap_or(Value::Null))
}

pub async fn discover_tools(session: &PageSession, fallback_url: &str) -> MbResult<Value> {
    let val = eval_js_value(session, discovery_script(), 15_000).await?;
    let url = val
        .get("url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_url)
        .to_string();
    let raw_tools = val
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let tools: Vec<Value> = raw_tools
        .into_iter()
        .map(|t| {
            let mut obj = Map::new();
            obj.insert(
                "name".into(),
                t.get("name").cloned().unwrap_or_else(|| json!("")),
            );
            obj.insert(
                "description".into(),
                t.get("description").cloned().unwrap_or_else(|| json!("")),
            );
            obj.insert(
                "source".into(),
                t.get("source")
                    .cloned()
                    .unwrap_or_else(|| json!("imperative")),
            );
            obj.insert(
                "inputSchema".into(),
                t.get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
            );
            if let Some(method) = t.get("method").and_then(Value::as_str) {
                obj.insert("method".into(), json!(method));
            }
            if let Some(action) = t.get("action").and_then(Value::as_str) {
                obj.insert("action".into(), json!(action));
            }
            if t.get("readOnly") == Some(&Value::Bool(true)) {
                obj.insert("readOnly".into(), json!(true));
            }
            Value::Object(obj)
        })
        .collect();
    let count = tools.len();
    Ok(json!({
        "ok": true,
        "url": url,
        "count": count,
        "tools": tools,
    }))
}

pub async fn is_tool_read_only(session: &PageSession, name: &str) -> bool {
    let script = tool_readonly_check_script(name);
    eval_js_value(session, &script, 8_000)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub async fn invoke_tool(session: &PageSession, name: &str, input: &Value) -> MbResult<Value> {
    let script = call_tool_script(name, input);
    let val = eval_js_value(session, &script, 30_000).await?;
    if val.get("notFound") == Some(&Value::Bool(true)) {
        return Err(MbError::new(
            "tool_not_found",
            format!("WebMCP tool `{name}` not found on current page"),
        ));
    }
    Ok(val)
}
