//! Installed skill and Claude history filesystem owner. No Node filesystem ports.
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{LazyLock, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

fn entries(path: &Path) -> Vec<fs::DirEntry> {
    let mut rows: Vec<_> = fs::read_dir(path)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .collect();
    rows.sort_by_key(|e| e.file_name());
    rows
}
fn slice(path: &Path, start: u64, len: u64) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = vec![];
    file.take(len).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn stamp(time: SystemTime) -> io::Result<String> {
    let (sign, duration) = match time.duration_since(UNIX_EPOCH) {
        Ok(elapsed) => (1.0, elapsed),
        Err(before) => (-1.0, before.duration()),
    };
    let ms = sign
        * (duration.as_secs() as f64 * 1000.0 + f64::from(duration.subsec_nanos()) / 1_000_000.0);
    crate::js::date_to_iso_string(crate::http_send::stat_date_ms(ms))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Invalid time value"))
}

pub struct BundledSkills {
    root: PathBuf,
    names: OnceLock<HashSet<String>>,
}

impl BundledSkills {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            names: OnceLock::new(),
        }
    }
    fn contains(&self, name: &str) -> bool {
        self.names
            .get_or_init(|| {
                entries(&self.root)
                    .into_iter()
                    .filter(|e| e.path().join("SKILL.md").exists())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .contains(name)
    }
}
fn metadata(path: &Path, provider: &str, source: &str, bundled: &BundledSkills) -> Value {
    static DELIMITER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^---\s*$").unwrap());
    static NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^name:\s*(.+)$").unwrap());
    static DESCRIPTION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?m)^description:\s*(.+)$").unwrap());
    let body = slice(path, 0, 65536).unwrap_or_default();
    let front = if body.starts_with("---") {
        DELIMITER.split(&body).nth(1).unwrap_or("")
    } else {
        ""
    };
    let folder = path
        .parent()
        .and_then(Path::file_name)
        .unwrap_or_default()
        .to_string_lossy();
    let field = |re: &Regex, default: &str| {
        let raw = re
            .captures(front)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .unwrap_or(default);
        let raw = crate::js::js_trim(raw);
        let raw = raw.strip_prefix(['\'', '"']).unwrap_or(raw);
        raw.strip_suffix(['\'', '"']).unwrap_or(raw).to_owned()
    };
    let layer = if source == "plugin" || source == "project" {
        source
    } else if path.components().any(|c| c.as_os_str() == ".system") {
        "cli"
    } else if bundled.contains(folder.as_ref()) {
        "bundled"
    } else {
        "user"
    };
    json!({"provider":provider,"source":source,"layer":layer,"name":field(&NAME, &folder),
        "description":field(&DESCRIPTION, ""),"path":path.to_string_lossy(),
        "updatedAt":fs::metadata(path).and_then(|s| s.modified()).and_then(stamp).ok()})
}
// path.join in the retired API normalized lexical components before walking.
fn normalize(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some_and(|n| n != "..") {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
fn scan(
    root: &Path,
    provider: &str,
    source: &str,
    depth: usize,
    bundled: &BundledSkills,
    seen: &mut HashSet<PathBuf>,
    out: &mut Vec<Value>,
) {
    for e in entries(root) {
        let Ok(kind) = e.file_type() else { continue };
        let name = e.file_name();
        if kind.is_file() && name == "SKILL.md" {
            let path = e.path();
            if seen.insert(fs::canonicalize(&path).unwrap_or_else(|_| path.clone())) {
                out.push(metadata(&path, provider, source, bundled));
            }
        } else if kind.is_dir()
            && depth > 0
            && !["node_modules", ".git", ".converted"]
                .iter()
                .any(|s| name == *s)
        {
            scan(&e.path(), provider, source, depth - 1, bundled, seen, out);
        }
    }
}
pub fn installed(home: &Path, projects: &[PathBuf], bundled: &BundledSkills) -> Value {
    let mut seen = HashSet::new();
    let mut out = vec![];
    for (dir, provider, source, depth) in [
        (".claude/skills", "claude", "global", 3),
        (".claude/plugins/cache", "claude", "plugin", 8),
        (".codex/skills", "codex", "global", 4),
        (".agents/skills", "codex", "shared", 3),
        (".gemini/config/skills", "agy", "global", 3),
        (".gemini/skills", "agy", "global", 3),
    ] {
        scan(
            &normalize(&home.join(dir)),
            provider,
            source,
            depth,
            bundled,
            &mut seen,
            &mut out,
        );
    }
    for root in projects {
        for (dir, provider) in [
            (".claude/skills", "claude"),
            (".codex/skills", "codex"),
            (".agents/skills", "codex"),
        ] {
            scan(
                &normalize(&root.join(dir)),
                provider,
                "project",
                3,
                bundled,
                &mut seen,
                &mut out,
            );
        }
    }
    // Sorting is performed by the addon with the current V8 localeCompare.
    Value::Array(out)
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
}
pub fn history_file(home: &Path, project: &str, id: &str) -> Option<PathBuf> {
    if project.is_empty() || project.contains(['/', '\\']) || project == ".." || !valid_id(id) {
        return None;
    }
    Some(
        home.join("projects")
            .join(if project == "." { "" } else { project })
            .join(format!("{id}.jsonl")),
    )
}
use crate::js::{json_parse, truthy, JsString, JsValue as J};
fn field<'a>(v: &'a J, key: &str) -> &'a J {
    v.get(key).unwrap_or(&J::Undefined)
}
fn prefix(s: &JsString, n: usize) -> J {
    J::String(s.truncate_units(n))
}
fn summary(path: &Path, linked: &HashSet<String>) -> io::Result<J> {
    let stat = fs::metadata(path)?;
    let head = slice(path, 0, stat.len().min(192 * 1024))?;
    let tail = slice(
        path,
        stat.len().saturating_sub(128 * 1024),
        stat.len().min(128 * 1024),
    )?;
    let mut cwd = J::string("");
    let mut title = J::string("");
    let mut last = J::string("");
    let mut preview = JsString::new();
    for line in head.split('\n').chain(tail.split('\n')) {
        if !line.starts_with('{') {
            continue;
        }
        let Ok(v) = json_parse(line) else { continue };
        if !truthy(&cwd) && truthy(field(&v, "cwd")) {
            cwd = field(&v, "cwd").clone();
        }
        if field(&v, "type") == &J::string("ai-title") && truthy(field(&v, "aiTitle")) {
            title = field(&v, "aiTitle").clone();
        }
        if field(&v, "type") == &J::string("last-prompt") && truthy(field(&v, "lastPrompt")) {
            last = field(&v, "lastPrompt").clone();
        }
        if preview.is_empty() && field(&v, "type") == &J::string("user") {
            if let J::String(v) = field(field(&v, "message"), "content") {
                preview = v.clone();
            }
        }
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let id = name.strip_suffix(".jsonl").unwrap_or(&name);
    Ok(J::object(vec![
        ("id", J::string(id)),
        (
            "project",
            J::string(
                &path
                    .parent()
                    .and_then(Path::file_name)
                    .unwrap_or_default()
                    .to_string_lossy(),
            ),
        ),
        ("cwd", cwd),
        (
            "title",
            if truthy(&title) {
                title
            } else if truthy(&last) {
                last.clone()
            } else if !preview.is_empty() {
                prefix(&preview, 160)
            } else {
                J::string("(untitled)")
            },
        ),
        (
            "preview",
            if truthy(&last) {
                last
            } else {
                prefix(&preview, 240)
            },
        ),
        ("size", J::Number(stat.len() as f64)),
        (
            "createdAt",
            J::string(&stamp(stat.created().unwrap_or(UNIX_EPOCH))?),
        ),
        ("updatedAt", J::string(&stamp(stat.modified()?)?)),
        ("linked", J::Bool(linked.contains(id))),
    ]))
}
pub fn history(home: &Path, linked: &HashSet<String>) -> J {
    let mut out = vec![];
    for p in entries(&home.join("projects")) {
        if !p.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for file in entries(&p.path()) {
            if !file.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = file.file_name().to_string_lossy().into_owned();
            if !name
                .to_ascii_lowercase()
                .strip_suffix(".jsonl")
                .is_some_and(valid_id)
            {
                continue;
            }
            if let Ok(v) = summary(&file.path(), linked) {
                out.push(v);
            }
        }
    }
    out.sort_by(
        |a, b| match (field(b, "updatedAt"), field(a, "updatedAt")) {
            (J::String(b), J::String(a)) => b.cmp(a),
            _ => std::cmp::Ordering::Equal,
        },
    );
    J::Array(out)
}
pub struct Failure {
    pub error: io::Error,
    pub syscall: &'static str,
    pub path: PathBuf,
}
pub fn remove(
    home: &Path,
    project: &str,
    id: &str,
    linked: &HashSet<String>,
) -> Result<Value, Failure> {
    let missing = || json!({"ok":false,"error":"Claude session not found"});
    let Some(path) = history_file(home, project, id) else {
        return Ok(missing());
    };
    if !path.exists() {
        return Ok(missing());
    }
    if linked.contains(id) {
        return Ok(json!({"ok":false,"error":"Session is linked to MultiCC and is protected"}));
    }
    let stat = fs::metadata(&path).map_err(|error| Failure {
        error,
        syscall: "stat",
        path: path.clone(),
    })?;
    fs::remove_file(&path).map_err(|error| Failure {
        error,
        syscall: "unlink",
        path: path.clone(),
    })?;
    for extra in [
        path.parent().unwrap().join(id),
        home.join("tasks").join(id),
        home.join("session-env").join(id),
    ] {
        if fs::symlink_metadata(&extra).is_ok_and(|m| m.is_dir()) {
            let _ = fs::remove_dir_all(extra);
        } else {
            let _ = fs::remove_file(extra);
        }
    }
    Ok(json!({"ok":true,"freed":stat.len()}))
}
