//! Session environment collection/restore. Call filesystem operations on a worker.
use crate::js::serde::{js_string, truthy, utf16_prefix};
use crate::windows_tools::valid_filename;
use base64::{engine::general_purpose::STANDARD, Engine};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, OnceLock, Weak,
    },
};
#[derive(Clone)]
pub struct Limits {
    pub file: u64,
    pub skill: u64,
    pub skills: usize,
    pub asset_file: u64,
    pub asset_total: u64,
    pub builtin: String,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            file: 512 * 1024,
            skill: 2 * 1024 * 1024,
            skills: 20,
            asset_file: 5 * 1024 * 1024,
            asset_total: 20 * 1024 * 1024,
            builtin: String::new(),
        }
    }
}
fn fallback<'a>(v: &'a Value, key: &str, default: &'a str) -> String {
    let v = &v[key];
    if truthy(v) {
        js_string(v)
    } else {
        default.into()
    }
}
fn items(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or(&[])
}
fn entries(v: &Value) -> Vec<(&String, &Value)> {
    v.as_object()
        .map(|m| m.iter().collect())
        .unwrap_or_default()
}
fn text(v: &Value) -> String {
    if truthy(v) {
        js_string(v)
    } else {
        String::new()
    }
}
fn read_dir(path: &Path) -> Vec<fs::DirEntry> {
    let mut rows = fs::read_dir(path)
        .map(|it| it.filter_map(Result::ok).collect::<Vec<_>>())
        .unwrap_or_default();
    rows.sort_by_key(|e| e.file_name());
    rows
}
pub fn safe_relative(v: &Value) -> Option<String> {
    let raw = text(v);
    if raw.is_empty() || raw.contains(['\\', '\0']) || Path::new(&raw).is_absolute() {
        return None;
    }
    let mut parts = Vec::new();
    for component in Path::new(&raw).components() {
        match component {
            Component::Normal(s) => parts.push(s.to_string_lossy().into_owned()),
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::CurDir => (),
            _ => return None,
        }
    }
    Some(if parts.is_empty() {
        ".".into()
    } else {
        // Archive keys and walk_skill always use '/', including on Windows.
        parts.join("/")
    })
}
pub fn safe_memory(v: &Value) -> Option<String> {
    let raw = text(v);
    if raw.is_empty()
        || raw.starts_with('.')
        || raw.contains(['/', '\\', '\0'])
        || (cfg!(windows) && !valid_filename(&raw))
    {
        None
    } else {
        Some(raw)
    }
}
pub fn skill_name(v: &Value) -> Option<String> {
    let raw = text(v).trim().to_owned();
    if !(3..=64).contains(&raw.encode_utf16().count())
        || (cfg!(windows) && !valid_filename(&raw))
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    {
        None
    } else {
        Some(raw)
    }
}
pub fn read_scope(dir: &Path, limits: &Limits) -> Value {
    let mut files = Map::new();
    let mut skipped = Vec::new();
    for e in read_dir(dir) {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || !e.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let Ok(stat) = fs::metadata(e.path()) else {
            continue;
        };
        if stat.len() > limits.file {
            skipped.push(
                json!({"name":name,"reason":format!("file {}B > {}B cap",stat.len(),limits.file)}),
            );
            continue;
        }
        match fs::read(e.path()) {
            Ok(b) => {
                files.insert(
                    name,
                    Value::String(String::from_utf8_lossy(&b).into_owned()),
                );
            }
            Err(e) => skipped.push(json!({"name":name,"reason":e.to_string()})),
        }
    }
    json!({"files":files,"skipped":skipped})
}
pub fn collect_scopes(scopes: &Value, limits: &Limits) -> Value {
    let mut result = Map::new();
    for item in items(scopes) {
        let name = text(&item["scope"]);
        let dir = &item["dir"];
        let entry = if truthy(dir) {
            let mut out = Map::new();
            out.insert("dir".into(), dir.clone());
            out.extend(
                read_scope(Path::new(&js_string(dir)), limits)
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            Value::Object(out)
        } else {
            json!({"dir":null,"files":{},"skipped":[{"name":"*","reason":"scope not resolvable for this session"}]})
        };
        result.insert(name, entry);
    }
    Value::Object(result)
}
pub fn corpus(scopes: &Value, messages: &Value, limits: &Limits) -> String {
    let mut parts = Vec::new();
    for (_, scope) in entries(scopes) {
        for (_, content) in entries(&scope["files"]) {
            parts.push(if content.is_null() {
                String::new()
            } else {
                js_string(content)
            });
        }
    }
    if let Some(rows) = messages.as_array() {
        let recent = Value::Array(rows[rows.len().saturating_sub(300)..].to_vec());
        parts.push(String::from_utf16_lossy(&utf16_prefix(
            &crate::js::serde::js_json_stringify(&recent),
            256 * 1024,
        )));
    }
    let joined = parts.join("\n");
    if limits.builtin.is_empty() {
        joined
    } else {
        joined.replace(&limits.builtin, " ")
    }
}
#[inline]
fn is_skill_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-')
}

pub fn detect(corpus: &str, installed: &Value) -> Value {
    let mut tokens = HashSet::new();
    let bytes = corpus.as_bytes();
    let mut start = None;
    for (idx, &b) in bytes.iter().enumerate() {
        if is_skill_token_byte(b) {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take() {
            tokens.insert(&corpus[s..idx]);
        }
    }
    if let Some(s) = start {
        tokens.insert(&corpus[s..]);
    }

    let mut found = BTreeSet::new();
    for skill in items(installed) {
        let Some(name) = skill_name(&skill["name"]) else {
            continue;
        };
        let matched = if !name.is_empty() && name.bytes().all(is_skill_token_byte) {
            tokens.contains(name.as_str())
        } else {
            let pattern = format!(
                r"(^|[^A-Za-z0-9_.-]){}($|[^A-Za-z0-9_.-])",
                regex::escape(&name)
            );
            Regex::new(&pattern).is_ok_and(|r| r.is_match(corpus))
        };
        if matched {
            found.insert(name);
        }
    }
    json!(found)
}
fn binary(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}
fn walk_skill(
    dir: &Path,
    prefix: &str,
    files: &mut Vec<Value>,
    bytes: &mut u64,
    truncated: &mut bool,
    cap: u64,
) {
    for e in read_dir(dir) {
        let name = e.file_name().to_string_lossy().into_owned();
        if matches!(name.as_str(), ".git" | "node_modules" | ".DS_Store") {
            continue;
        }
        let Ok(kind) = e.file_type() else {
            continue;
        };
        if kind.is_symlink() {
            continue;
        }
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        if kind.is_dir() {
            walk_skill(&e.path(), &rel, files, bytes, truncated, cap);
            continue;
        }
        if !kind.is_file() {
            continue;
        }
        let Ok(stat) = fs::metadata(e.path()) else {
            continue;
        };
        if bytes.saturating_add(stat.len()) > cap {
            *truncated = true;
            continue;
        }
        let Ok(data) = fs::read(e.path()) else {
            continue;
        };
        let bin = binary(&data);
        files.push(json!({"rel":rel,"encoding":if bin{"base64"}else{"utf8"},"content":if bin{STANDARD.encode(data)}else{String::from_utf8_lossy(&data).into_owned()}}));
        *bytes += stat.len();
    }
}
pub fn collect_skill(dir: &Path, limits: &Limits) -> Value {
    let (mut files, mut bytes, mut truncated) = (Vec::new(), 0, false);
    walk_skill(
        dir,
        "",
        &mut files,
        &mut bytes,
        &mut truncated,
        limits.skill,
    );
    json!({"files":files,"bytes":bytes,"truncated":truncated})
}
pub fn collect_skills(installed: &Value, names: &Value, limits: &Limits) -> Value {
    let mut by = BTreeMap::new();
    for skill in items(installed) {
        if let Some(name) = skill_name(&skill["name"]) {
            if truthy(&skill["path"]) {
                by.entry(name).or_insert(skill);
            }
        }
    }
    let mut out = Vec::new();
    for name in items(names).iter().take(limits.skills) {
        let Some(skill) = by.get(&js_string(name)) else {
            out.push(json!({"name":name,"missing":true}));
            continue;
        };
        let path = PathBuf::from(js_string(&skill["path"]));
        let folder = collect_skill(path.parent().unwrap_or(Path::new(".")), limits);
        let mut entry = json!({"name":name,"source":if truthy(&skill["source"]){skill["source"].clone()}else{Value::Null},"provider":if truthy(&skill["provider"]){skill["provider"].clone()}else{Value::Null}});
        entry
            .as_object_mut()
            .unwrap()
            .extend(folder.as_object().unwrap().clone());
        out.push(entry);
    }
    json!(out)
}
fn base64_bytes(text: &str) -> Vec<u8> {
    let clean: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            '-' => Some('+'),
            '_' => Some('/'),
            c if c.is_ascii_alphanumeric() || c == '+' || c == '/' => Some(c),
            _ => None,
        })
        .collect();
    let mut clean = clean;
    while clean.len() % 4 == 1 {
        clean.pop();
    }
    while !clean.len().is_multiple_of(4) {
        clean.push('=');
    }
    STANDARD.decode(clean).unwrap_or_default()
}
fn install_skill(
    payload: &BTreeMap<String, (bool, String)>,
    root: &Path,
    name: &str,
) -> io::Result<String> {
    let dest = root.join(name);
    fs::create_dir_all(&dest)?;
    for (rel, (encoded, content)) in payload {
        let file = dest.join(rel);
        fs::create_dir_all(file.parent().unwrap_or(&dest))?;
        fs::write(
            file,
            if *encoded {
                base64_bytes(content)
            } else {
                content.as_bytes().to_vec()
            },
        )?;
    }
    Ok(dest.to_string_lossy().into_owned())
}
fn skill_restore_lock(root: &Path) -> io::Result<Arc<Mutex<()>>> {
    // Different spellings (including symlinks) of one root share a transaction.
    // Only worker threads wait here; the registry never holds a lock during IO.
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Weak<Mutex<()>>>>> = OnceLock::new();
    fs::create_dir_all(root)?;
    let root = fs::canonicalize(root)?;
    let mut locks = LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .map_err(|_| io::Error::other("skill restore lock registry poisoned"))?;
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&root).and_then(Weak::upgrade) {
        return Ok(lock);
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(root, Arc::downgrade(&lock));
    Ok(lock)
}
// Validate the entire payload before creating the skill. A file may also
// conflict with the parent directory of another file, in either input order.
fn valid_windows_skill_paths<'a>(paths: impl Iterator<Item = &'a str>) -> bool {
    let mut files = HashSet::new();
    for path in paths {
        if !path.split('/').all(valid_filename) || !files.insert(path.to_uppercase()) {
            return false;
        }
    }
    files.iter().all(|path| {
        path.match_indices('/')
            .all(|(i, _)| !files.contains(&path[..i]))
    })
}

fn restore_skill(skill: &Value, root: &Path, limits: &Limits) -> io::Result<Value> {
    let Some(name) = skill_name(&skill["name"]) else {
        return Ok(
            json!({"name":skill.get("name"),"status":"rejected","note":"unsafe skill name"}),
        );
    };
    let files = items(&skill["files"]);
    if files.is_empty() {
        return Ok(json!({"name":name,"status":"rejected","note":"bundle contains no files"}));
    }
    let mut payload = BTreeMap::new();
    for f in files {
        let Some(rel) = safe_relative(&f["rel"]) else {
            return Ok(
                json!({"name":name,"status":"rejected","note":format!("unsafe file path: {}",js_string(&f["rel"]))}),
            );
        };
        payload.insert(rel, (f["encoding"] == "base64", text(&f["content"])));
    }
    if cfg!(windows) && !valid_windows_skill_paths(payload.keys().map(String::as_str)) {
        return Ok(
            json!({"name":name,"status":"rejected","note":"unsafe or conflicting Windows file paths"}),
        );
    }
    if !payload.contains_key("SKILL.md") {
        return Ok(json!({"name":name,"status":"rejected","note":"bundle skill has no SKILL.md"}));
    }
    // Collection, conflict-name selection and every file write are one unit.
    // A second import must never observe another worker's partially written skill.
    let lock = skill_restore_lock(root)?;
    let _transaction = lock
        .lock()
        .map_err(|_| io::Error::other("skill restore transaction poisoned"))?;
    let existing = root.join(&name);
    if existing.join("SKILL.md").exists() {
        let unlimited = Limits {
            skill: u64::MAX,
            ..limits.clone()
        };
        let old = collect_skill(&existing, &unlimited);
        let old: BTreeMap<_, _> = items(&old["files"])
            .iter()
            .map(|f| (text(&f["rel"]), text(&f["content"])))
            .collect();
        if old.len() == payload.len() && payload.iter().all(|(k, (_, v))| old.get(k) == Some(v)) {
            return Ok(
                json!({"name":name,"status":"identical","dir":existing.to_string_lossy(),"note":"already installed"}),
            );
        }
        for attempt in 0..5 {
            let candidate = if attempt == 0 {
                format!("{name}-imported")
            } else {
                format!("{name}-imported-{attempt}")
            };
            if !root.join(&candidate).join("SKILL.md").exists() {
                let dir = install_skill(&payload, root, &candidate)?;
                return Ok(
                    json!({"name":name,"status":"renamed","dir":dir,"note":format!("conflicts with local {name}; installed as {candidate}")}),
                );
            }
        }
        return Ok(json!({"name":name,"status":"skipped","note":"all import names occupied"}));
    }
    let dir = install_skill(&payload, root, &name)?;
    Ok(json!({"name":name,"status":"installed","dir":dir}))
}
pub fn restore_skills(skills: &Value, root: &Path, limits: &Limits) -> Value {
    let mut out = Vec::new();
    for skill in items(skills) {
        if !truthy(skill) || truthy(&skill["missing"]) {
            out.push(json!({"name":skill.get("name"),"status":"missing","note":"skill was not found at export time"}));
            continue;
        }
        match restore_skill(skill, root, limits) {
            Ok(v) => out.push(v),
            Err(e) => {
                out.push(json!({"name":skill["name"],"status":"failed","note":e.to_string()}))
            }
        }
    }
    json!(out)
}
pub fn restore_memory(scopes: &Value, targets: &Value, provenance: &Value) -> Value {
    let mut report = Map::new();
    for (scope, payload) in entries(scopes) {
        if scope == "session" {
            report.insert(
                scope.clone(),
                json!({"written":[],"skipped":[],"note":"restored via the memoryFiles payload"}),
            );
            continue;
        }
        let global = matches!(scope.as_str(), "machine" | "cli" | "shared");
        let target = &targets[scope];
        let files = entries(&payload["files"]);
        let (mut written, mut skipped) = (Vec::new(), Vec::new());
        if !truthy(&target["dir"]) {
            if !files.is_empty() {
                skipped.push(json!({"name":"*","reason":if global{format!("{scope} scope is not resolvable on this machine")}else{"no session to fold this scope into".into()}}));
            }
            report.insert(scope.clone(), json!({"written":written,"skipped":skipped}));
            continue;
        }
        let dir = PathBuf::from(text(&target["dir"]));
        let header = if global && truthy(provenance) {
            format!("<!-- multicc handoff: imported into the {scope} memory scope from source session \"{}\" ({}), exported {}. It came from another machine — verify before relying on it. -->\n",
        if truthy(&provenance["label"]){text(&provenance["label"])}else{fallback(provenance,"sessionId","a source session")},fallback(provenance,"cli","unknown cli"),fallback(provenance,"exportedAt","unknown time"))
        } else {
            String::new()
        };
        for (raw, content) in files {
            let Some(base) = safe_memory(&json!(raw)) else {
                skipped.push(json!({"name":raw,"reason":"unsafe file name"}));
                continue;
            };
            let name = format!("{}{base}", text(&target["prefix"]));
            let write = (|| -> io::Result<bool> {
                fs::create_dir_all(&dir)?;
                let dest = dir.join(&name);
                let mut file = match fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(dest)
                {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
                    Err(error) => return Err(error),
                };
                file.write_all(format!("{header}{}", js_string(content)).as_bytes())?;
                Ok(true)
            })();
            match write {
                Ok(true) => written.push(name),
                Ok(false) => skipped.push(json!({"name":name,"reason":"already exists locally"})),
                Err(e) => skipped.push(json!({"name":name,"reason":e.to_string()})),
            }
        }
        report.insert(scope.clone(), json!({"written":written,"skipped":skipped}));
    }
    Value::Object(report)
}
pub fn remote(v: &Value) -> Option<String> {
    static WIN_DRIVE_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static URL_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static SCP_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let raw = text(v).trim().to_owned();
    if raw.is_empty()
        || raw.starts_with(['/', '.'])
        || WIN_DRIVE_RE
            .get_or_init(|| Regex::new(r"(?i)^[a-z]:[\\/]").unwrap())
            .is_match(&raw)
    {
        return None;
    }
    let url = URL_RE.get_or_init(|| {
        Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://(?:[^/@]*@)?([^/:?#]+)(?::\d+)?/(.*)$").unwrap()
    });
    let scp = SCP_RE.get_or_init(|| Regex::new(r"^(?:[^/@\s]*@)?([^:/\s]+):(.*)$").unwrap());
    let m = url.captures(&raw).or_else(|| scp.captures(&raw))?;
    let rest = m[2].trim_start_matches('/');
    let rest = if rest.to_ascii_lowercase().ends_with(".git") {
        &rest[..rest.len() - 4]
    } else {
        rest
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(' ') {
        return None;
    }
    Some(format!("{}/{}", m[1].to_lowercase(), rest.to_lowercase()))
}
pub fn same_repository(a: &Value, b: &Value) -> Value {
    match (remote(a), remote(b)) {
        (Some(a), Some(b)) => json!(a == b),
        _ => Value::Null,
    }
}
pub fn extract_assets(messages: &Value, tmp: &Path) -> Vec<String> {
    static MD_IMG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static HTML_IMG_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static LOCAL_PATH_RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();

    let prefix = tmp.join("multicc_").to_string_lossy().into_owned();
    let upload = Regex::new(&format!(r"{}[A-Za-z0-9_.-]+", regex::escape(&prefix))).unwrap();
    let md = MD_IMG_RE.get_or_init(|| {
        Regex::new(r#"!\[[^\]]*\]\(\s*(file://[^)\s]+|/[^)\s]+)\s*(?:"[^"]*")?\s*\)"#).unwrap()
    });
    let html =
        HTML_IMG_RE.get_or_init(|| Regex::new(r#"(?i)<img[^>]+src=["']([^"']+)["']"#).unwrap());
    let local = LOCAL_PATH_RE.get_or_init(|| {
        Regex::new(
            r"^(?:file://|/(?:tmp|Users|home|var|private|opt|Volumes|mnt|root|data)/|[A-Za-z]:[\\/])",
        )
        .unwrap()
    });
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |value: &str| {
        let value = value.strip_prefix("file://").unwrap_or(value).to_owned();
        if !value.is_empty() && seen.insert(value.clone()) {
            out.push(value);
        }
    };
    for m in items(messages) {
        let Some(content) = m["content"].as_str() else {
            continue;
        };
        for cap in upload.find_iter(content) {
            add(cap.as_str());
        }
        for re in [&md, &html] {
            for cap in re.captures_iter(content) {
                if local.is_match(&cap[1]) {
                    add(&cap[1]);
                }
            }
        }
    }
    out
}
pub fn collect_assets(messages: &Value, tmp: &Path, limits: &Limits) -> Value {
    let (mut files, mut skipped, mut total, mut truncated) = (Vec::new(), Vec::new(), 0u64, false);
    let prefix = tmp.join("multicc_").to_string_lossy().into_owned();
    for path in extract_assets(messages, tmp) {
        let Ok(stat) = fs::metadata(&path) else {
            skipped.push(json!({"path":path,"reason":"missing (temp files are cleaned up)"}));
            continue;
        };
        let extension = Path::new(&path)
            .extension()
            .and_then(|x| x.to_str())
            .unwrap_or("")
            .to_lowercase();
        let reason = if !stat.is_file() {
            Some("not a regular file".to_owned())
        } else if !path.starts_with(&prefix)
            && !["png", "jpg", "jpeg", "gif", "webp", "svg", "bmp", "avif"]
                .contains(&extension.as_str())
        {
            Some("non-image local reference".into())
        } else if stat.len() > limits.asset_file {
            Some(format!("file {}B > {}B cap", stat.len(), limits.asset_file))
        } else if total.saturating_add(stat.len()) > limits.asset_total {
            truncated = true;
            Some("total asset budget exceeded".into())
        } else {
            None
        };
        if let Some(reason) = reason {
            skipped.push(json!({"path":path,"reason":reason}));
            continue;
        }
        match fs::read(&path) {
            Ok(bytes) => {
                files.push(json!({"path":path,"name":Path::new(&path).file_name().map(|n|n.to_string_lossy()),"size":stat.len(),"encoding":"base64","content":STANDARD.encode(bytes)}));
                total += stat.len();
            }
            Err(e) => skipped.push(json!({"path":path,"reason":e.to_string()})),
        }
    }
    json!({"files":files,"skipped":skipped,"totalBytes":total,"truncated":truncated})
}
fn base36(mut value: u64) -> String {
    let mut out = Vec::new();
    loop {
        out.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(value % 36) as usize]);
        value /= 36;
        if value == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap()
}
pub fn restore_assets(assets: &Value, tmp: &Path, counter: &AtomicU64, now: u64) -> Value {
    let mut mapping = Vec::new();
    for asset in items(&assets["files"]) {
        let Some(name) = safe_relative(&asset["name"]) else {
            continue;
        };
        let seq = counter.fetch_add(1, Ordering::Relaxed) + 1;
        let dest = tmp.join(format!(
            "multicc_handoff_{}_{}_{}",
            base36(now),
            seq,
            name.replace(['/', '\\'], "_")
        ));
        let result = (|| -> io::Result<()> {
            let mut opts = fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(&dest)?;
            file.write_all(&base64_bytes(&text(&asset["content"])))
        })();
        if result.is_ok() {
            mapping.push(json!({"from":asset["path"],"to":dest.to_string_lossy()}));
        }
    }
    json!(mapping)
}
pub fn rewrite(text: &str, mapping: &Value) -> String {
    let mut out = text.to_owned();
    for m in items(mapping) {
        let from = text_value(&m["from"]);
        let to = text_value(&m["to"]);
        if !from.is_empty() && !to.is_empty() {
            out = out.replace(&from, &to);
        }
    }
    out
}
fn text_value(v: &Value) -> String {
    text(v)
}
pub fn render(input: &Value) -> String {
    let payload = &input["payload"];
    let meta = &payload["sessionMeta"];
    let ctx = &payload["contextDeps"];
    let git = &input["gitNote"];
    let label = if truthy(&meta["label"]) {
        js_string(&meta["label"])
    } else {
        meta.get("id").map(js_string).unwrap_or("undefined".into())
    };
    let mut lines=vec!["# HANDOFF.md - session environment handoff notes".into(),"".into(),
        format!("> Exported by multicc session bundle v{} at {};",fallback(payload,"v","?"),fallback(payload,"exportedAt","unknown time")),
        format!("> source session \"{label}\" ({}, model {}).",fallback(meta,"cli","claude"),fallback(meta,"model","default")),"".into(),"## Source repository / branch".into(),
        format!("- Project directory name: {} (path on the source machine: {})",if truthy(&ctx["dirName"]){text(&ctx["dirName"])}else{fallback(meta,"dirId","unknown")},fallback(ctx,"dirPath","unknown")),
        format!("- Source remote: {} - the code layer replays only onto the same repository; a directory with a different origin keeps its own history and the replay is skipped (see the Git recovery notes below)",fallback(ctx,"repoRemote","(no origin, or not exported)")),
        format!("- Source branch: {} (base branch: {})",fallback(meta,"branch","unknown"),fallback(ctx,"baseBranch","unknown"))];
    if truthy(git) {
        lines.push(format!("- Git recovery notes: {}", js_string(git)));
    }
    lines.extend(["".into(),"## Model / Provider".into(),format!("- Source model: {} - carried in the bundle and written into the new session on import.",fallback(meta,"model","(default)")),
        "- Providers do not travel with the bundle: the source machine's provider selection, environment variables, and credentials are never carried; the target machine serves this handoff with its own provider. On import, targetProviderId may point at a provider configured on this machine; if omitted, this machine's default provider for the CLI is used.".into(),
        "- If the source model does not exist on this machine's provider (the source machine may have used another vendor), change the session settings to a model available here instead of requesting a cross-provider model name.".into(),
        "".into(),"## Project instruction files".into()]);
    let docs = entries(&ctx["projectDocs"]);
    if docs.is_empty() {
        lines.push("- (the source working tree had no CLAUDE.md / AGENTS.md)".into());
    } else {
        for (name, _) in docs {
            lines.push(format!("- {name} (carried in the bundle; see the bundle for content and restore it if the target repository lacks it)"));
        }
    }
    lines.extend(["".into(), "## Memory restore report".into()]);
    for (scope, entry) in entries(&input["memoryReport"]) {
        let written = items(&entry["written"]);
        let skipped = items(&entry["skipped"]);
        let names = written
            .iter()
            .take(8)
            .map(js_string)
            .collect::<Vec<_>>()
            .join(", ");
        let suffix = if names.is_empty() {
            String::new()
        } else {
            format!(" ({names}{})", if written.len() > 8 { "..." } else { "" })
        };
        let skipped = if skipped.is_empty() {
            String::new()
        } else {
            format!(
                ", skipped {} ({}...)",
                skipped.len(),
                skipped
                    .iter()
                    .take(5)
                    .map(|v| text(&v["name"]))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        lines.push(format!(
            "- {scope}: wrote {} files{suffix}{skipped}",
            written.len()
        ));
    }
    lines.extend(["".into(), "## Skill installation report".into()]);
    let skills = items(&input["skillResults"]);
    if skills.is_empty() {
        lines.push(
            "- This bundle carried no skills (or none of the referenced skills were detected)."
                .into(),
        );
    } else {
        for r in skills {
            lines.push(format!(
                "- {}: {}{}",
                text(&r["name"]),
                text(&r["status"]),
                if truthy(&r["note"]) {
                    format!(" ({})", js_string(&r["note"]))
                } else {
                    String::new()
                }
            ));
        }
        lines.push("- Copied to ~/.agents/skills; skill-sync distributes them to each CLI's skills directory.".into());
    }
    lines.extend([
        "".into(),
        "## Files referenced by the conversation (images / attachments)".into(),
    ]);
    let assets = items(&input["assetMapping"]);
    if assets.is_empty() {
        lines.push("- None carried (the conversation referenced no local files, or the referenced temporary files were already cleaned on the source machine).".into());
    } else {
        lines.push("Local files referenced in the conversation came with the bundle; paths in the history were rewritten to the new locations below:".into());
        for m in assets.iter().take(20) {
            lines.push(format!("- {} -> {}", text(&m["from"]), text(&m["to"])));
        }
        if assets.len() > 20 {
            lines.push(format!("- ...{} in total", assets.len()));
        }
        lines.push("- Note: temporary directories are cleaned by the system; move files you need long-term into the project directory or session memory.".into());
    }
    lines.extend(["".into(),"## Suggested next steps to rebuild context".into(),
        "1. Read the memory files in the folder containing this file first (narrow scopes such as task memory were folded in here with a prefix); machine-, CLI- and project-shared memory went back to their own global folders, where every session on this machine reads them.".into(),
        "2. Use `git log <base branch>..HEAD` to see the increments this session completed; unmerged work lives on this session's worktree branch.".into(),
        "3. Missing project instruction files (listed above) can be requested from the source machine or restored from contextDeps.projectDocs in the bundle.".into(),
        "4. The provider is decided by this machine: the bundle carries no source provider configuration or credentials, and the imported copy is already attached to a local provider; use targetProviderId to point at a provider configured here when you need a specific one.".into()]);
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod migration_tests {
    use super::*;
    use std::{sync::Barrier, thread};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            loop {
                let path = std::env::temp_dir().join(format!(
                    "multicc-handoff-migration-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create handoff fixture: {error}"),
                }
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upload_filename_stops_before_chinese_prose_while_markdown_preserves_unicode() {
        let messages = json!([{"content": "/tmp/multicc_123_ab.png中文说明 ![](/tmp/附件.png)"}]);
        assert_eq!(
            extract_assets(&messages, Path::new("/tmp")),
            vec!["/tmp/multicc_123_ab.png", "/tmp/附件.png"]
        );
    }

    #[test]
    fn concurrent_memory_imports_keep_one_complete_winner_and_existing_files() {
        const WORKERS: usize = 8;
        let fixture = Fixture::new();
        fs::write(fixture.0.join("existing.md"), "local knowledge").unwrap();
        let barrier = Arc::new(Barrier::new(WORKERS));
        let results = thread::scope(|scope| {
            let handles: Vec<_> = (0..WORKERS)
                .map(|index| {
                    let root = fixture.0.clone();
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        let content = format!("import-{index}\n").repeat(16384);
                        let scopes = json!({"shared":{"files":{
                            "existing.md":"must not replace local knowledge",
                            "race.md":content
                        }}});
                        let targets = json!({"shared":{"dir":root,"prefix":""}});
                        barrier.wait();
                        let report = restore_memory(&scopes, &targets, &Value::Null);
                        (content, report)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let winners: Vec<_> = results
            .iter()
            .filter(|(_, report)| report["shared"]["written"] == json!(["race.md"]))
            .collect();
        assert_eq!(winners.len(), 1);
        assert_eq!(
            fs::read(fixture.0.join("race.md")).unwrap(),
            winners[0].0.as_bytes()
        );
        assert_eq!(
            fs::read_to_string(fixture.0.join("existing.md")).unwrap(),
            "local knowledge"
        );
        for (_, report) in &results {
            let skipped = items(&report["shared"]["skipped"]);
            assert!(skipped.iter().any(|entry| entry
                == &json!({
                    "name":"existing.md","reason":"already exists locally"
                })));
            if report["shared"]["written"] == json!([]) {
                assert!(skipped.iter().any(|entry| entry
                    == &json!({
                        "name":"race.md","reason":"already exists locally"
                    })));
            }
        }
    }

    #[test]
    fn windows_skill_paths_reject_device_names_and_case_collisions() {
        for other in [
            "references/NUL.txt",
            "references/guide.",
            "references/guide.txt:info",
            "REFERENCES/GUIDE.TXT",
            "References",
        ] {
            assert!(!valid_windows_skill_paths(
                ["SKILL.md", "references/guide.txt", other].into_iter()
            ));
        }
        assert!(valid_windows_skill_paths(
            ["SKILL.md", "references/guide.txt", "references/说明.md"].into_iter()
        ));
    }

    #[test]
    fn repeated_nested_skill_import_is_identical() {
        let fixture = Fixture::new();
        let skills = json!([{"name":"nested-skill","files":[
            {"rel":"SKILL.md","content":"example"},
            {"rel":"references/readme.md","content":"reference"}
        ]}]);
        let restore = || restore_skills(&skills, &fixture.0, &Limits::default());
        assert_eq!(restore()[0]["status"], "installed");
        assert_eq!(restore()[0]["status"], "identical");
        assert!(!fixture.0.join("nested-skill-imported").exists());
    }

    fn skill_payload(content: &str) -> Value {
        json!([{"name":"fixture-skill","files":[
            {"rel":"SKILL.md","content":content},
            {"rel":"reference.txt","content":content}
        ]}])
    }

    #[test]
    fn concurrent_conflicting_skills_get_distinct_complete_imports_without_changing_local_skill() {
        const WORKERS: usize = 5;
        let fixture = Fixture::new();
        let local = fixture.0.join("fixture-skill");
        fs::create_dir(&local).unwrap();
        fs::write(local.join("SKILL.md"), "local skill").unwrap();
        fs::write(local.join("reference.txt"), "local reference").unwrap();
        let barrier = Arc::new(Barrier::new(WORKERS));
        let results = thread::scope(|scope| {
            let handles: Vec<_> = (0..WORKERS)
                .map(|index| {
                    // The ./ alias must acquire the same root lock.
                    let root = if index % 2 == 0 {
                        fixture.0.clone()
                    } else {
                        fixture.0.join(".")
                    };
                    let barrier = barrier.clone();
                    scope.spawn(move || {
                        let content = format!("skill-import-{index}\n").repeat(8192);
                        let skills = skill_payload(&content);
                        barrier.wait();
                        let result = restore_skills(&skills, &root, &Limits::default());
                        (content, result)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        let mut destinations = HashSet::new();
        for (content, result) in results {
            assert_eq!(result[0]["status"], "renamed");
            let dir = PathBuf::from(result[0]["dir"].as_str().unwrap());
            assert!(destinations.insert(fs::canonicalize(&dir).unwrap()));
            assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), content.as_bytes());
            assert_eq!(
                fs::read(dir.join("reference.txt")).unwrap(),
                content.as_bytes()
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
        }
        assert_eq!(destinations.len(), WORKERS);
        assert_eq!(
            fs::read_to_string(local.join("SKILL.md")).unwrap(),
            "local skill"
        );
        assert_eq!(
            fs::read_to_string(local.join("reference.txt")).unwrap(),
            "local reference"
        );
        let exhausted = restore_skills(
            &skill_payload("different content"),
            &fixture.0,
            &Limits::default(),
        );
        assert_eq!(exhausted[0]["status"], "skipped");
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), WORKERS + 1);
    }

    #[test]
    fn concurrent_identical_skills_install_once_and_then_compare_complete_files() {
        const WORKERS: usize = 8;
        let fixture = Fixture::new();
        let barrier = Arc::new(Barrier::new(WORKERS));
        let content = "same complete skill\n".repeat(8192);
        let results = thread::scope(|scope| {
            let handles: Vec<_> = (0..WORKERS)
                .map(|_| {
                    let root = fixture.0.clone();
                    let barrier = barrier.clone();
                    let skills = skill_payload(&content);
                    scope.spawn(move || {
                        barrier.wait();
                        restore_skills(&skills, &root, &Limits::default())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect::<Vec<_>>()
        });
        assert_eq!(
            results
                .iter()
                .filter(|r| r[0]["status"] == "installed")
                .count(),
            1
        );
        assert_eq!(
            results
                .iter()
                .filter(|r| r[0]["status"] == "identical")
                .count(),
            WORKERS - 1
        );
        let dir = fixture.0.join("fixture-skill");
        assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), content.as_bytes());
        assert_eq!(
            fs::read(dir.join("reference.txt")).unwrap(),
            content.as_bytes()
        );
        assert_eq!(fs::read_dir(&fixture.0).unwrap().count(), 1);
    }
}
