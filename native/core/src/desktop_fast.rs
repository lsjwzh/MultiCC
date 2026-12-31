//! Low-token, high-speed desktop execution primitives inspired by non-realtime
//! line-streaming Computer Use planners (StarDive / Freefall).
//!
//! Provides:
//! 1. Bilingual local instant-intent matching (`parse_instant_intent`) so simple
//!    navigation, scrolling, tab/zoom shortcuts, and app focus bypass extra LLM
//!    planning round-trips.
//! 2. Compact line-command DSL compilation (`compile_action_script`) so an LLM
//!    can emit 3-10 sequential GUI actions in ~40 output tokens instead of
//!    multi-turn JSON tool loops.
//! 3. Token-frugal Accessibility (`see`) table compaction (`format_compact_see`)
//!    and UI state fingerprinting (`ui_fingerprint`) for adaptive settle waits.

use serde_json::{json, Value};

pub const MAX_SCRIPT_STEPS: usize = 200;

/// Map common localized Chinese/short app names to canonical macOS app names
/// while keeping unknown app strings intact for `MultiCCAgent` fuzzy matching.
pub fn normalize_app_alias(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '“' | '”'));
    match trimmed.to_ascii_lowercase().as_str() {
        "飞书" | "lark" => "Feishu".to_string(),
        "微信" | "weixin" => "WeChat".to_string(),
        "企业微信" | "wxwork" => "WeCom".to_string(),
        "钉钉" => "DingTalk".to_string(),
        "浏览器" | "谷歌浏览器" | "chrome" | "chrome浏览器" => {
            "Google Chrome".to_string()
        }
        "safari浏览器" => "Safari".to_string(),
        "访达" => "Finder".to_string(),
        "备忘录" => "Notes".to_string(),
        "日历" => "Calendar".to_string(),
        "终端" => "Terminal".to_string(),
        "预览" => "Preview".to_string(),
        "邮件" => "Mail".to_string(),
        "音乐" => "Music".to_string(),
        "系统设置" | "设置" => "System Settings".to_string(),
        _ => trimmed.to_string(),
    }
}

/// Match a single natural-language micro-intent into deterministic agent steps
/// without requiring an extra model planning turn.
pub fn parse_instant_intent(raw: &str) -> Option<Vec<Value>> {
    let cleaned = raw
        .trim()
        .trim_end_matches(|c: char| {
            matches!(c, '。' | '！' | '？' | '.' | '!' | '?' | '，' | ',' | ';')
        })
        .trim();
    if cleaned.is_empty() || cleaned.chars().count() > 120 {
        return None;
    }
    let lower = cleaned.to_lowercase();

    let single = match lower.as_str() {
        // Vertical & horizontal scrolling (autoPoint centers on active window / display)
        "向下滚动" | "往下滚动" | "向下滑" | "往下滑" | "下滑" | "滚下去" | "scroll down" =>
        {
            json!({"op": "scroll", "autoPoint": true, "amount": -6})
        }
        "再往下滑" | "再往下滑一点" | "再向下滑一点" | "往下滑一点" | "向下滑一点"
        | "scroll down a bit" => {
            json!({"op": "scroll", "autoPoint": true, "amount": -4})
        }
        "大幅向下滑" | "快点往下滑" | "快速下滑" | "scroll down fast" => {
            json!({"op": "scroll", "autoPoint": true, "amount": -14})
        }
        "向上滚动" | "往上滚动" | "向上滑" | "往上滑" | "上滑" | "滚上去" | "scroll up" =>
        {
            json!({"op": "scroll", "autoPoint": true, "amount": 6})
        }
        "再往上滑" | "再往上滑一点" | "往上滑一点" | "向上滑一点" | "scroll up a bit" =>
        {
            json!({"op": "scroll", "autoPoint": true, "amount": 4})
        }
        "向左滚动" | "向左滑" | "往左滑" | "scroll left" => {
            json!({"op": "scroll", "autoPoint": true, "amount": 0, "amountX": 6})
        }
        "向右滚动" | "向右滑" | "往右滑" | "scroll right" => {
            json!({"op": "scroll", "autoPoint": true, "amount": 0, "amountX": -6})
        }
        "回到顶部" | "滚到顶部" | "到顶部" | "scroll to top" | "go to top" => {
            json!({"op": "press", "keys": "cmd+up"})
        }
        "滚到底部" | "到底部" | "滑到底部" | "scroll to bottom" | "go to bottom" => {
            json!({"op": "press", "keys": "cmd+down"})
        }
        "下一页" | "翻下一页" | "向下翻页" | "page down" => {
            json!({"op": "press", "keys": "pagedown"})
        }
        "上一页" | "翻上一页" | "向上翻页" | "page up" => {
            json!({"op": "press", "keys": "pageup"})
        }

        // Tabs, navigation & zoom
        "下一个标签页"
        | "切换下一个标签页"
        | "切换下一个标签"
        | "切到下一个标签"
        | "下一个tab"
        | "next tab" => {
            json!({"op": "press", "keys": "cmd+shift+]"})
        }
        "上一个标签页"
        | "切换上一个标签页"
        | "切换上一个标签"
        | "切到上一个标签"
        | "上一个tab"
        | "previous tab"
        | "prev tab" => {
            json!({"op": "press", "keys": "cmd+shift+["})
        }
        "新建标签页" | "新开标签页" | "打开新标签页" | "new tab" => {
            json!({"op": "press", "keys": "cmd+t"})
        }
        "关闭标签页" | "关闭当前标签页" | "关闭当前页" | "close tab" => {
            json!({"op": "press", "keys": "cmd+w"})
        }
        "恢复标签页"
        | "恢复关闭的标签页"
        | "重新打开关闭的标签页"
        | "reopen tab"
        | "reopen closed tab" => {
            json!({"op": "press", "keys": "cmd+shift+t"})
        }
        "刷新" | "刷新页面" | "重新加载" | "refresh" | "reload" => {
            json!({"op": "press", "keys": "cmd+r"})
        }
        "放大" | "放大页面" | "放大视图" | "zoom in" => {
            json!({"op": "press", "keys": "cmd+equal"})
        }
        "缩小" | "缩小页面" | "缩小视图" | "zoom out" => {
            json!({"op": "press", "keys": "cmd+minus"})
        }
        "重置缩放" | "恢复默认大小" | "实际大小" | "reset zoom" => {
            json!({"op": "press", "keys": "cmd+0"})
        }
        "后退" | "返回上一页" | "go back" | "navigate back" => {
            json!({"op": "press", "keys": "cmd+["})
        }
        "前进" | "前往下一页" | "go forward" | "navigate forward" => {
            json!({"op": "press", "keys": "cmd+]"})
        }

        // Standard editing & confirmation chords
        "全选" | "select all" => json!({"op": "press", "keys": "cmd+a"}),
        "复制" | "copy" => json!({"op": "press", "keys": "cmd+c"}),
        "粘贴" | "paste" => json!({"op": "press", "keys": "cmd+v"}),
        "剪切" | "cut" => json!({"op": "press", "keys": "cmd+x"}),
        "撤销" | "undo" => json!({"op": "press", "keys": "cmd+z"}),
        "重做" | "redo" => json!({"op": "press", "keys": "cmd+shift+z"}),
        "保存" | "save" => json!({"op": "press", "keys": "cmd+s"}),
        "回车" | "按回车" | "确认回车" | "press enter" | "press return" => {
            json!({"op": "press", "keys": "return"})
        }
        "取消" | "按esc" | "按下esc" | "press esc" | "press escape" => {
            json!({"op": "press", "keys": "escape"})
        }
        _ => Value::Null,
    };

    if !single.is_null() {
        return Some(vec![single]);
    }

    // App focus / launch prefix patterns
    for (prefix, launch) in [
        ("打开应用 ", true),
        ("启动 ", true),
        ("打开 ", true),
        ("打开", true),
        ("切换到 ", false),
        ("切换到", false),
        ("切到 ", false),
        ("切到", false),
        ("激活 ", false),
        ("激活", false),
        ("聚焦 ", false),
        ("open app ", true),
        ("launch ", true),
        ("open ", true),
        ("switch to ", false),
        ("activate ", false),
        ("focus ", false),
    ] {
        if let Some(rest) = strip_prefix_ci(cleaned, prefix) {
            let target = rest.trim();
            // Reject URLs, file paths, or compound multi-clause instructions so we never
            // hijack complex tasks that actually require planning.
            if !target.is_empty()
                && target.chars().count() <= 48
                && !target.contains('/')
                && !target.contains("://")
                && !target.contains('，')
                && !target.contains("然后")
                && !target.contains("并")
                && !target.to_ascii_lowercase().contains(" and ")
                && !target.to_ascii_lowercase().contains(" then ")
            {
                let app = normalize_app_alias(target);
                return Some(vec![json!({
                    "op": "activate",
                    "app": app,
                    "rawApp": target,
                    "launch": launch,
                })]);
            }
        }
    }

    None
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut text_chars = text.char_indices();
    for p_ch in prefix.chars() {
        let (_, t_ch) = text_chars.next()?;
        if !t_ch.to_lowercase().eq(p_ch.to_lowercase()) {
            return None;
        }
    }
    let byte_idx = text_chars.next().map(|(i, _)| i).unwrap_or(text.len());
    Some(&text[byte_idx..])
}

/// Tokenize one DSL command line while respecting single/double quotes and backslash escapes.
fn tokenize_line(line: &str) -> Result<Vec<String>, String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut token_started = false;
    let mut chars = line.chars().peekable();

    while let Some(ch) = chars.next() {
        if let Some(q) = in_quote {
            if ch == '\\' {
                if let Some(next) = chars.next() {
                    match next {
                        'n' => cur.push('\n'),
                        't' => cur.push('\t'),
                        'r' => cur.push('\r'),
                        other => cur.push(other),
                    }
                } else {
                    return Err("trailing backslash inside quoted argument".to_string());
                }
            } else if ch == q {
                in_quote = None;
            } else {
                cur.push(ch);
            }
            continue;
        }

        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                token_started = true;
            }
            '#' if !token_started => {
                break;
            }
            c if c.is_whitespace() => {
                if token_started {
                    tokens.push(std::mem::take(&mut cur));
                    token_started = false;
                }
            }
            other => {
                cur.push(other);
                token_started = true;
            }
        }
    }

    if in_quote.is_some() {
        return Err(format!("unterminated quote in line: {line}"));
    }
    if token_started {
        tokens.push(cur);
    }
    Ok(tokens)
}

/// Split a multi-line (or unquoted `;`-separated) action script into logical lines.
fn split_script_statements(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;

    for ch in script.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_quote.is_some() && ch == '\\' {
            cur.push(ch);
            escaped = true;
            continue;
        }
        if let Some(q) = in_quote {
            cur.push(ch);
            if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                in_quote = Some(ch);
                cur.push(ch);
            }
            '\n' | '\r' | ';' => {
                let trimmed = cur.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('#') {
                    out.push(trimmed.to_string());
                }
                cur.clear();
            }
            other => cur.push(other),
        }
    }
    let trimmed = cur.trim();
    if !trimmed.is_empty() && !trimmed.starts_with('#') {
        out.push(trimmed.to_string());
    }
    out
}

fn parse_num(s: &str, label: &str, line_no: usize) -> Result<f64, String> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("line {}: invalid {label} '{s}'", line_no))
}

fn parse_int(s: &str, label: &str, line_no: usize) -> Result<i64, String> {
    s.parse::<i64>()
        .map_err(|_| format!("line {}: invalid integer {label} '{s}'", line_no))
}

/// Compile a compact StarDive/Freefall-style multi-line action script into
/// normalized `MultiCCAgent` step JSON objects.
pub fn compile_action_script(script: &str) -> Result<Vec<Value>, String> {
    let statements = split_script_statements(script);
    if statements.is_empty() {
        return Err("script contains no actionable commands".to_string());
    }

    let mut steps = Vec::with_capacity(statements.len());
    for (idx, stmt) in statements.iter().enumerate() {
        let line_no = idx + 1;
        let tokens = tokenize_line(stmt).map_err(|e| format!("line {line_no}: {e}"))?;
        if tokens.is_empty() {
            continue;
        }
        let cmd = tokens[0].to_ascii_lowercase();
        let args = &tokens[1..];

        let step = match cmd.as_str() {
            "activate" | "focus" | "open" | "launch" => {
                if args.is_empty() {
                    return Err(format!("line {line_no}: '{cmd}' requires an app name"));
                }
                let raw_app = args.join(" ");
                json!({
                    "op": "activate",
                    "app": normalize_app_alias(&raw_app),
                    "rawApp": raw_app,
                    "launch": matches!(cmd.as_str(), "open" | "launch"),
                })
            }
            "see" => {
                let mut obj = json!({"op": "see"});
                if !args.is_empty() {
                    let raw_app = args.join(" ");
                    obj["app"] = json!(normalize_app_alias(&raw_app));
                }
                obj
            }
            "move" | "click" | "dclick" | "rclick" | "double-click" | "right-click" => {
                if args.len() < 2 {
                    return Err(format!("line {line_no}: '{cmd}' requires X Y coordinates"));
                }
                let x = parse_num(&args[0], "X", line_no)?;
                let y = parse_num(&args[1], "Y", line_no)?;
                if cmd == "move" {
                    json!({"op": "move", "x": x, "y": y})
                } else {
                    let button = if matches!(cmd.as_str(), "rclick" | "right-click") {
                        "right"
                    } else {
                        "left"
                    };
                    let count = if matches!(cmd.as_str(), "dclick" | "double-click") {
                        2
                    } else {
                        1
                    };
                    json!({"op": "click", "x": x, "y": y, "button": button, "count": count})
                }
            }
            "click-el" | "dclick-el" | "rclick-el" => {
                if args.is_empty() {
                    return Err(format!("line {line_no}: '{cmd}' requires ELEM_ID"));
                }
                let button = if cmd == "rclick-el" { "right" } else { "left" };
                let count = if cmd == "dclick-el" { 2 } else { 1 };
                let snap = args.get(1).cloned().unwrap_or_else(|| "latest".to_string());
                json!({
                    "op": "click",
                    "on": args[0],
                    "snapshot": snap,
                    "button": button,
                    "count": count,
                })
            }
            "click-text" => {
                if args.is_empty() {
                    return Err(format!("line {line_no}: 'click-text' requires query text"));
                }
                json!({
                    "op": "click",
                    "query": args.join(" "),
                    "snapshot": "latest",
                    "liveFallback": true,
                })
            }
            "set" => {
                if args.len() < 2 {
                    return Err(format!("line {line_no}: 'set' requires ELEM_ID VALUE"));
                }
                json!({
                    "op": "set",
                    "on": args[0],
                    "snapshot": "latest",
                    "value": args[1..].join(" "),
                })
            }
            "type-el" => {
                if args.len() < 2 {
                    return Err(format!("line {line_no}: 'type-el' requires ELEM_ID TEXT"));
                }
                json!({
                    "op": "type",
                    "on": args[0],
                    "snapshot": "latest",
                    "text": args[1..].join(" "),
                })
            }
            "type" => {
                if args.is_empty() {
                    return Err(format!("line {line_no}: 'type' requires text"));
                }
                json!({
                    "op": "type",
                    "text": args.join(" "),
                })
            }
            "press" | "key" | "hotkey" => {
                if args.is_empty() {
                    return Err(format!("line {line_no}: '{cmd}' requires key chord"));
                }
                let mut obj = json!({"op": "press", "keys": args[0]});
                if let Some(rep_str) = args.get(1) {
                    let rep = parse_int(rep_str, "repeat", line_no)?;
                    if !(1..=50).contains(&rep) {
                        return Err(format!("line {line_no}: repeat must be between 1 and 50"));
                    }
                    obj["repeat"] = json!(rep);
                }
                obj
            }
            "scroll" => {
                if args.is_empty() {
                    return Err(format!(
                        "line {line_no}: 'scroll' requires X Y AMOUNT or direction (down/up/left/right) [AMOUNT]"
                    ));
                }
                let dir = args[0].to_ascii_lowercase();
                if matches!(dir.as_str(), "down" | "up" | "left" | "right") {
                    let mag = match args.get(1) {
                        Some(s) => parse_int(s, "amount", line_no)?.abs().clamp(1, 50),
                        None => 6,
                    };
                    match dir.as_str() {
                        "down" => json!({"op": "scroll", "autoPoint": true, "amount": -mag}),
                        "up" => json!({"op": "scroll", "autoPoint": true, "amount": mag}),
                        "left" => {
                            json!({"op": "scroll", "autoPoint": true, "amount": 0, "amountX": mag})
                        }
                        _ => {
                            json!({"op": "scroll", "autoPoint": true, "amount": 0, "amountX": -mag})
                        }
                    }
                } else {
                    if args.len() < 3 {
                        return Err(format!(
                            "line {line_no}: 'scroll' requires X Y AMOUNT (or direction)"
                        ));
                    }
                    let x = parse_num(&args[0], "X", line_no)?;
                    let y = parse_num(&args[1], "Y", line_no)?;
                    let amount = parse_num(&args[2], "AMOUNT", line_no)?;
                    let mut obj = json!({"op": "scroll", "x": x, "y": y, "amount": amount});
                    if let Some(ax) = args.get(3) {
                        obj["amountX"] = json!(parse_num(ax, "AMOUNT_X", line_no)?);
                    }
                    obj
                }
            }
            "drag" => {
                if args.len() < 4 {
                    return Err(format!("line {line_no}: 'drag' requires X1 Y1 X2 Y2 [MS]"));
                }
                let x1 = parse_num(&args[0], "X1", line_no)?;
                let y1 = parse_num(&args[1], "Y1", line_no)?;
                let x2 = parse_num(&args[2], "X2", line_no)?;
                let y2 = parse_num(&args[3], "Y2", line_no)?;
                let mut obj = json!({"op": "drag", "x": x1, "y": y1, "x2": x2, "y2": y2});
                if let Some(ms_str) = args.get(4) {
                    let ms = parse_int(ms_str, "MS", line_no)?.clamp(80, 3000);
                    obj["ms"] = json!(ms);
                }
                obj
            }
            "wait" | "sleep" => {
                let ms = match args.first() {
                    Some(s) => parse_int(s, "ms", line_no)?.clamp(0, 30_000),
                    None => 150,
                };
                json!({"op": "wait", "ms": ms})
            }
            "wait-stable" | "settle" => {
                let timeout_ms = match args.first() {
                    Some(s) => parse_int(s, "timeout_ms", line_no)?.clamp(50, 10_000),
                    None => 1200,
                };
                let settle_ms = match args.get(1) {
                    Some(s) => parse_int(s, "settle_ms", line_no)?.clamp(40, 2_000),
                    None => 120,
                };
                json!({
                    "op": "wait-stable",
                    "timeoutMs": timeout_ms,
                    "settleMs": settle_ms,
                })
            }
            "verify" => {
                let mut obj = json!({"op": "verify"});
                let mut count = 0usize;
                for item in args {
                    let Some((k, v)) = item.split_once('=') else {
                        return Err(format!(
                            "line {line_no}: 'verify' expects key=value pairs (front-app=..., title=..., element=..., file=..., timeout=...)"
                        ));
                    };
                    let val = v.trim_matches(|c| matches!(c, '"' | '\''));
                    match k.to_ascii_lowercase().as_str() {
                        "front-app" | "frontapp" | "app" => {
                            obj["frontApp"] = json!(normalize_app_alias(val));
                            count += 1;
                        }
                        "title" | "window-title" => {
                            obj["windowTitleContains"] = json!(val);
                            count += 1;
                        }
                        "element" | "query" => {
                            obj["elementQuery"] = json!(val);
                            count += 1;
                        }
                        "file" => {
                            obj["fileExists"] = json!(val);
                            count += 1;
                        }
                        "timeout" | "timeout-ms" => {
                            let ms = parse_int(val, "timeout", line_no)?.clamp(0, 15_000);
                            obj["timeoutMs"] = json!(ms);
                        }
                        other => {
                            return Err(format!("line {line_no}: unknown verify key '{other}'"));
                        }
                    }
                }
                if count == 0 {
                    return Err(format!(
                        "line {line_no}: 'verify' requires at least one check (front-app=..., title=..., element=..., file=...)"
                    ));
                }
                obj
            }
            "done" => {
                continue;
            }
            _ => {
                if let Some(instant_steps) = parse_instant_intent(stmt) {
                    steps.extend(instant_steps);
                    if steps.len() > MAX_SCRIPT_STEPS {
                        return Err(format!("script exceeds maximum {MAX_SCRIPT_STEPS} steps"));
                    }
                    continue;
                }
                return Err(format!("line {line_no}: unknown action command '{cmd}'"));
            }
        };

        steps.push(step);
        if steps.len() > MAX_SCRIPT_STEPS {
            return Err(format!("script exceeds maximum {MAX_SCRIPT_STEPS} steps"));
        }
    }

    if steps.is_empty() {
        return Err("script contains no executable steps".to_string());
    }
    Ok(steps)
}

/// Format a verbose `MultiCCAgent` `see` JSON response into a compact, low-token
/// summary (~85-90% fewer tokens than raw element dictionaries).
pub fn format_compact_see(reply: &Value, max_elements: usize) -> Value {
    if reply.get("ok") != Some(&Value::Bool(true)) {
        return reply.clone();
    }
    let elements = reply
        .get("elements")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let cap = max_elements.clamp(1, 300);
    let shown = elements.len().min(cap);

    let snapshot = reply.get("snapshot").and_then(Value::as_str).unwrap_or("");
    let app = reply.get("app").and_then(Value::as_str).unwrap_or("");
    let pid = reply.get("pid").and_then(Value::as_i64).unwrap_or(0);
    let window = reply.get("window").and_then(Value::as_str).unwrap_or("");

    let mut lines = Vec::with_capacity(shown + 2);
    lines.push(format!(
        "# snapshot {snapshot} app={app} pid={pid} window={window:?}"
    ));

    for el in elements.iter().take(shown) {
        let id = el.get("id").and_then(Value::as_str).unwrap_or("?");
        let raw_role = el.get("role").and_then(Value::as_str).unwrap_or("element");
        let role = raw_role
            .strip_prefix("AX")
            .unwrap_or(raw_role)
            .to_ascii_lowercase();
        let label = el
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                el.get("title")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("");
        let val = el
            .get("value")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && Some(*s) != (!label.is_empty()).then_some(label));
        let x = el.get("x").and_then(Value::as_i64).unwrap_or(0);
        let y = el.get("y").and_then(Value::as_i64).unwrap_or(0);
        let w = el.get("width").and_then(Value::as_i64).unwrap_or(0);
        let h = el.get("height").and_then(Value::as_i64).unwrap_or(0);
        let enabled = el.get("enabled").and_then(Value::as_bool).unwrap_or(true);

        let mut line = format!("{id} {role}");
        if !label.is_empty() {
            line.push_str(&format!(" {label:?}"));
        }
        if let Some(v) = val {
            let short_v: String = v.chars().take(48).collect();
            line.push_str(&format!(" value={short_v:?}"));
        }
        if !enabled {
            line.push_str(" [disabled]");
        }
        line.push_str(&format!(" @{x},{y} {w}x{h}"));
        lines.push(line);
    }

    let agent_truncated = reply
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let list_truncated = agent_truncated || elements.len() > shown;
    if elements.len() > shown {
        lines.push(format!(
            "# ... {} more elements omitted (pass higher limit or compact=false)",
            elements.len() - shown
        ));
    }

    let mut out = json!({
        "ok": true,
        "snapshot": snapshot,
        "app": app,
        "pid": pid,
        "window": window,
        "elementCount": elements.len(),
        "returnedCount": shown,
        "truncated": list_truncated,
        "summary": lines.join("\n"),
    });
    if let Some(bundle) = reply.get("bundle").filter(|v| !v.is_null()) {
        out["bundle"] = bundle.clone();
    }
    if let Some(wf) = reply.get("windowFrame").filter(|v| !v.is_null()) {
        out["windowFrame"] = wf.clone();
    }
    out
}

/// Deterministic structural digest of an Accessibility `see` or `windows` payload,
/// used for adaptive UI settle detection (`wait-stable`) without vision token cost.
pub fn ui_fingerprint(payload: &Value) -> String {
    if let Some(elems) = payload.get("elements").and_then(Value::as_array) {
        let app = payload.get("app").and_then(Value::as_str).unwrap_or("");
        let win = payload.get("window").and_then(Value::as_str).unwrap_or("");
        let wf = payload
            .get("windowFrame")
            .map(Value::to_string)
            .unwrap_or_default();
        let mut buf = format!("see:{app}:{win}:{wf}:n={}", elems.len());
        for el in elems.iter().take(60) {
            let role = el.get("role").and_then(Value::as_str).unwrap_or("");
            let title = el.get("title").and_then(Value::as_str).unwrap_or("");
            let desc = el.get("description").and_then(Value::as_str).unwrap_or("");
            let val = el.get("value").and_then(Value::as_str).unwrap_or("");
            let x = el.get("x").and_then(Value::as_i64).unwrap_or(0);
            let y = el.get("y").and_then(Value::as_i64).unwrap_or(0);
            let w = el.get("width").and_then(Value::as_i64).unwrap_or(0);
            let h = el.get("height").and_then(Value::as_i64).unwrap_or(0);
            buf.push_str(&format!("|{role}:{title}:{desc}:{val}:{x},{y},{w},{h}"));
        }
        return buf;
    }
    if let Some(wins) = payload.get("windows").and_then(Value::as_array) {
        let mut buf = format!("win:n={}", wins.len());
        for w in wins.iter().take(25) {
            let app = w.get("app").and_then(Value::as_str).unwrap_or("");
            let title = w.get("title").and_then(Value::as_str).unwrap_or("");
            let bounds = w.get("bounds").map(Value::to_string).unwrap_or_default();
            buf.push_str(&format!("|{app}:{title}:{bounds}"));
        }
        return buf;
    }
    payload.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instant_intents_cover_bilingual_scroll_tabs_zoom_and_app_focus() {
        let down = parse_instant_intent("向下滚动。").expect("scroll down");
        assert_eq!(down[0]["op"], "scroll");
        assert_eq!(down[0]["amount"], -6);
        assert_eq!(down[0]["autoPoint"], true);

        let next_tab = parse_instant_intent("切换下一个标签页").expect("next tab");
        assert_eq!(next_tab[0], json!({"op": "press", "keys": "cmd+shift+]"}));

        let zoom = parse_instant_intent("放大页面").expect("zoom in");
        assert_eq!(zoom[0], json!({"op": "press", "keys": "cmd+equal"}));

        let open_feishu = parse_instant_intent("切换到 飞书").expect("activate feishu");
        assert_eq!(open_feishu[0]["op"], "activate");
        assert_eq!(open_feishu[0]["app"], "Feishu");
        assert_eq!(open_feishu[0]["launch"], false);

        // Multi-clause complex request must NOT be hijacked by instant intent.
        assert!(parse_instant_intent("打开飞书然后给张三发消息").is_none());
        assert!(parse_instant_intent("open https://example.com").is_none());
    }

    #[test]
    fn compile_action_script_parses_multiline_freefall_dsl_and_instant_lines() {
        let script = r#"
            # Focus Feishu, search, submit, and verify
            activate "飞书"
            click-text "搜索"
            type "蓝牙耳机"
            press return
            向下滚动
            wait-stable 1000 100
            verify front-app="Feishu" title="搜索" timeout=1200
            done "ok"
        "#;
        let steps = compile_action_script(script).expect("valid script");
        assert_eq!(steps.len(), 7);
        assert_eq!(steps[0]["op"], "activate");
        assert_eq!(steps[0]["app"], "Feishu");
        assert_eq!(steps[1]["op"], "click");
        assert_eq!(steps[1]["query"], "搜索");
        assert_eq!(steps[2], json!({"op": "type", "text": "蓝牙耳机"}));
        assert_eq!(steps[3], json!({"op": "press", "keys": "return"}));
        assert_eq!(steps[4]["op"], "scroll");
        assert_eq!(steps[4]["amount"], -6);
        assert_eq!(
            steps[5],
            json!({"op": "wait-stable", "timeoutMs": 1000, "settleMs": 100})
        );
        assert_eq!(steps[6]["op"], "verify");
        assert_eq!(steps[6]["frontApp"], "Feishu");
        assert_eq!(steps[6]["windowTitleContains"], "搜索");
        assert_eq!(steps[6]["timeoutMs"], 1200);
    }

    #[test]
    fn compile_action_script_supports_element_set_and_rejects_bad_syntax() {
        let steps = compile_action_script("set elem_2 \"hello world\"; click-el elem_5")
            .expect("semicolon script");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["op"], "set");
        assert_eq!(steps[0]["on"], "elem_2");
        assert_eq!(steps[0]["value"], "hello world");
        assert_eq!(steps[1]["op"], "click");
        assert_eq!(steps[1]["on"], "elem_5");

        assert!(compile_action_script("click 10").is_err());
        assert!(compile_action_script("type \"unterminated").is_err());
        assert!(compile_action_script("unknown_cmd 1 2").is_err());
    }

    #[test]
    fn format_compact_see_shrinks_element_json_into_summary_table() {
        let raw = json!({
            "ok": true,
            "snapshot": "ps1_abcd",
            "app": "Feishu",
            "pid": 42,
            "window": "工作台",
            "elements": [
                {"id": "elem_1", "role": "AXTextField", "description": "搜索", "value": "", "x": 120, "y": 80, "width": 300, "height": 28, "enabled": true},
                {"id": "elem_2", "role": "AXButton", "title": "发送", "x": 812, "y": 640, "width": 64, "height": 32, "enabled": true},
                {"id": "elem_3", "role": "AXButton", "title": "更多", "x": 900, "y": 640, "width": 40, "height": 32, "enabled": false}
            ],
            "truncated": false
        });
        let compact = format_compact_see(&raw, 2);
        assert_eq!(compact["ok"], true);
        assert_eq!(compact["elementCount"], 3);
        assert_eq!(compact["returnedCount"], 2);
        assert_eq!(compact["truncated"], true);
        assert!(compact.get("elements").is_none());
        let summary = compact["summary"].as_str().unwrap();
        assert!(summary.contains("elem_1 textfield \"搜索\" @120,80 300x28"));
        assert!(summary.contains("elem_2 button \"发送\" @812,640 64x32"));
        assert!(summary.contains("1 more elements omitted"));
    }
}
