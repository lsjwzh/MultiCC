use crate::js::{self, JsString, JsValue as V};
use regex::Regex;
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

mod ledger;
pub mod runtime;
pub mod settings;
pub mod spool;

pub const COMMAND: &str = "turn-hook";
const MAX_STDIN: u64 = 1024 * 1024;
const MAX_FILES: usize = 2000;
const JS_SPACE: &str = r"\u{0009}-\u{000D}\u{0020}\u{00A0}\u{1680}\u{2000}-\u{200A}\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}\u{FEFF}";

fn replace(
    value: &JsString,
    pattern: &Regex,
    replacement: impl Fn(&regex::Captures<'_>) -> String,
) -> JsString {
    let text = value.to_string_lossy();
    let mut out = Vec::new();
    let mut byte = 0;
    let mut unit = 0;
    for captures in pattern.captures_iter(&text) {
        let matched = captures.get(0).expect("whole match");
        let first = unit + text[byte..matched.start()].encode_utf16().count();
        out.extend_from_slice(&value.as_units()[unit..first]);
        out.extend(replacement(&captures).encode_utf16());
        unit = first + matched.as_str().encode_utf16().count();
        byte = matched.end();
    }
    out.extend_from_slice(&value.as_units()[unit..]);
    JsString::from_units(out)
}

fn redact(value: &JsString) -> JsString {
    static RULES: OnceLock<[Regex; 3]> = OnceLock::new();
    let [keys, names, tokens] = RULES.get_or_init(|| [
        Regex::new(r"(?-u:\b)(sk|pk|rk|ghp|gho|ghs|xox[abp])[-_][A-Za-z0-9_-]{8,}").unwrap(),
        Regex::new(&format!(r"(?i)(?-u:\b)(bearer|token|api[_-]?key|secret|password|passwd)(?-u:\b)[{JS_SPACE}]*[:=][{JS_SPACE}]*[^{JS_SPACE}]+")).unwrap(),
        Regex::new(r"(?-u:\b)[A-Za-z0-9+/_-]{32,}={0,2}").unwrap(),
    ]);
    let value = replace(value, keys, |_| "[redacted]".into());
    let value = replace(&value, names, |m| format!("{}=[redacted]", &m[1]));
    replace(&value, tokens, |_| "[redacted]".into())
}

fn prompt_head(prompt: Option<&V>) -> JsString {
    static WRAPPER_LINE: OnceLock<Regex> = OnceLock::new();
    let wrapper =
        WRAPPER_LINE.get_or_init(|| Regex::new(r"(?i)^(<[^>]+>|【[^】]*】|\[multicc)").unwrap());
    let prompt = prompt
        .filter(|value| js::truthy(value))
        .map_or_else(JsString::new, js::js_to_string);
    let head = prompt
        .as_units()
        .split(|&unit| unit == 10)
        .map(|line| JsString::from_units(line.to_vec()).trim())
        .find(|line| !line.is_empty() && !wrapper.is_match(&line.to_string_lossy()));
    let Some(head) = head else {
        return JsString::new();
    };
    let head = redact(&head);
    let mut clean = Vec::new();
    let mut space = false;
    for &unit in head.as_units() {
        if js::is_js_whitespace(unit) {
            if !space {
                clean.push(u16::from(b' '));
            }
            space = true;
        } else {
            clean.push(unit);
            space = false;
        }
    }
    if clean.len() > 80 {
        clean.truncate(79);
        clean.push('…' as u16);
    }
    JsString::from_units(clean)
}

fn bounded(value: Option<&V>, length: usize) -> V {
    match value {
        Some(V::String(text)) if !text.is_empty() => V::String(text.slice_units(0, length)),
        _ => V::Null,
    }
}

struct Identity<'a> {
    session: &'a str,
    epoch: &'a str,
    cli: &'a str,
    pid: u32,
}

fn project(raw: &V, identity: Identity<'_>, id: &str, at: u64) -> Option<V> {
    let V::String(event) = bounded(raw.get("hook_event_name"), 64) else {
        return None;
    };
    let turn = bounded(raw.get("turn_id"), 128);
    let epoch = js::js_to_number(&V::from(identity.epoch));
    let mut record = vec![
        ("v", V::Number(1.)),
        ("eventId", id.into()),
        ("ts", V::Number(at as f64)),
        ("sessionId", identity.session.into()),
        (
            "epoch",
            V::Number(if epoch.is_nan() || epoch == 0. {
                0.
            } else {
                epoch
            }),
        ),
        ("cli", bounded(Some(&V::from(identity.cli)), 32)),
        ("event", V::String(event.clone())),
        ("cliSessionId", bounded(raw.get("session_id"), 128)),
        (
            "turnId",
            if js::truthy(&turn) {
                turn
            } else {
                bounded(raw.get("prompt_id"), 128)
            },
        ),
        ("transcriptPath", bounded(raw.get("transcript_path"), 1024)),
        ("cliPid", V::Number(f64::from(identity.pid))),
    ];
    for (source, target, length) in [("source", "source", 32), ("reason", "reason", 64)] {
        if let Some(value) = raw.get(source).filter(|value| !value.is_nullish()) {
            record.push((target, bounded(Some(value), length)));
        }
    }
    if let Some(V::Bool(active)) = raw.get("stop_hook_active") {
        record.push(("stopHookActive", V::Bool(*active)));
    }
    if let Some(V::Array(tasks)) = raw.get("background_tasks") {
        record.push(("backgroundTasks", V::Number(tasks.len() as f64)));
    }
    for (source, target, length) in [
        ("notification_type", "notificationType", 64),
        ("tool_name", "toolName", 128),
    ] {
        if let Some(value) = raw.get(source).filter(|value| !value.is_nullish()) {
            record.push((target, bounded(Some(value), length)));
        }
    }
    if let Some(error) = raw.get("error").filter(|value| !value.is_nullish()) {
        record.push((
            "error",
            V::String(redact(&js::js_to_string(error).slice_units(0, 200))),
        ));
    }
    if event == "UserPromptSubmit" {
        record.push(("promptHead", V::String(prompt_head(raw.get("prompt")))));
    }
    Some(V::object(record))
}

fn session_component(session: &str) -> bool {
    (1..=128).contains(&session.len())
        && !matches!(session, "." | "..")
        && session
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn write_spool(dir: &Path, name: &str, value: &str) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        builder.mode(0o700);
        options.mode(0o600);
    }
    builder.create(dir)?;
    if fs::read_dir(dir).is_ok_and(|files| files.take(MAX_FILES).count() >= MAX_FILES) {
        return Ok(());
    }
    let tmp = dir.join(format!(".{name}.tmp"));
    let mut file = options.open(&tmp)?;
    let result = file
        .write_all(value.as_bytes())
        .and_then(|_| file.sync_all());
    drop(file);
    let result = result.and_then(|_| fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

pub fn run(mut input: impl Read, spool: &Path, session: &str, epoch: &str, cli: &str, pid: u32) {
    if spool.as_os_str().is_empty() || !session_component(session) {
        return;
    }
    let mut bytes = Vec::new();
    if input
        .by_ref()
        .take(MAX_STDIN + 1)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return;
    }
    if bytes.len() as u64 > MAX_STDIN {
        let _ = io::copy(&mut input, &mut io::sink());
        return;
    }
    let Ok(raw) = js::json_parse(&String::from_utf8_lossy(&bytes)) else {
        return;
    };
    let Ok(id) = crate::random_id::random_uuid_v4() else {
        return;
    };
    let at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let Some(record) = project(
        &raw,
        Identity {
            session,
            epoch,
            cli,
            pid,
        },
        &id,
        at,
    ) else {
        return;
    };
    if let Some(json) = js::json_stringify(&record) {
        let _ = write_spool(&spool.join(session), &format!("{at:015}-{id}.json"), &json);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_redacts_before_writing_and_chooses_the_first_prompt_line() {
        let raw = js::json_parse(r#"{"hook_event_name":"UserPromptSubmit","prompt_id":"p1","prompt":"<wrapper>\n中文sk-test-example88 继续\nignored","error":"api_key=test"}"#).unwrap();
        let record = project(
            &raw,
            Identity {
                session: "task-s1",
                epoch: "4",
                cli: "claude",
                pid: 12,
            },
            "test",
            100,
        )
        .unwrap();
        assert_eq!(record.get("turnId"), Some(&V::from("p1")));
        assert_eq!(
            record.get("promptHead"),
            Some(&V::from("中文[redacted] 继续"))
        );
        assert_eq!(record.get("error"), Some(&V::from("api_key=[redacted]")));
        assert_eq!(record.get("epoch"), Some(&V::Number(4.)));
        assert!(record.get("prompt").is_none());
    }

    #[test]
    fn spool_session_must_be_a_single_directory_component() {
        assert!(session_component("task-s_1.1"));
        assert!(!session_component(".."));
        assert!(!session_component("."));
        assert!(!session_component("test/other"));
    }
}
