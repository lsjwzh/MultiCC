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

const BUNDLED_UPDATES: &str = ".multicc-bundled-updates";

/// Names bundled skills used to ship under. Keep entries here permanently:
/// a machine can upgrade from any old version.
pub const RETIRED_BUNDLED_SKILLS: &[&str] = &[
    "computer-use", // -> multicc-computer-use (2026-09-25)
];

const RETIRED_PROVIDER_DIRS: &[&str] = &[
    ".claude/skills",
    ".codex/skills",
    ".hermes/skills",
    ".gemini/config/skills",
    ".gemini/skills",
];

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

fn bundled_version(path: &Path) -> io::Result<Option<u64>> {
    let marker = path.join(".skill-version");
    match fs::symlink_metadata(&marker) {
        Ok(metadata) if metadata.is_file() => Ok(fs::read_to_string(marker)?.trim().parse().ok()),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn copy_bundled_tree(source: &Path, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = destination.join(entry.file_name());
        if kind.is_dir() {
            copy_bundled_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), target)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid bundled skill file",
            ));
        }
    }
    Ok(())
}

#[cfg(unix)]
fn make_bundled_scripts_executable(skill: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    for (directory, all) in [("bin", true), ("scripts", false)] {
        for entry in entries(&skill.join(directory)) {
            if !entry.file_type()?.is_file() {
                continue;
            }
            let path = entry.path();
            let mut magic = [0; 2];
            if all || (fs::File::open(&path)?.read_exact(&mut magic).is_ok() && magic == *b"#!") {
                fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
            }
        }
    }
    Ok(())
}

/// Ensure executable bits (`0o755`) on files in `bin/` and `#!` scripts in `scripts/`.
pub fn ensure_scripts_executable(skill: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        make_bundled_scripts_executable(skill)
    }
    #[cfg(not(unix))]
    {
        let _ = skill;
        Ok(())
    }
}

fn remove_symlink_path(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        fs::remove_dir(path).or_else(|_| fs::remove_file(path))
    }
    #[cfg(not(windows))]
    {
        fs::remove_file(path)
    }
}

fn symlink_targets_retired(
    entry: &Path,
    provider_dir: &Path,
    name: &str,
    shared_root_norm: &Path,
    shared_root_canon: Option<&Path>,
) -> bool {
    let Ok(raw_target) = fs::read_link(entry) else {
        return false;
    };
    let resolved = if raw_target.is_absolute() {
        normalize(&raw_target)
    } else {
        normalize(&provider_dir.join(&raw_target))
    };
    let matches_under_root = |root: &Path, candidate: &Path| -> bool {
        let direct = root.join(name);
        if candidate == direct || candidate.starts_with(&direct) {
            return true;
        }
        let converted = root.join(".converted");
        if let Ok(rel) = candidate.strip_prefix(&converted) {
            let mut comps = rel.components();
            let _provider = comps.next();
            if let Some(std::path::Component::Normal(skill)) = comps.next() {
                if skill.to_str() == Some(name) {
                    return true;
                }
            }
        }
        false
    };

    if matches_under_root(shared_root_norm, &resolved) {
        return true;
    }
    if let Some(canon_root) = shared_root_canon {
        if matches_under_root(canon_root, &resolved) {
            return true;
        }
        if let Ok(canon_entry) = fs::canonicalize(entry) {
            if matches_under_root(canon_root, &canon_entry) {
                return true;
            }
        }
    }
    false
}

fn retire_single_bundled_skill(home: &Path, shared_root: &Path, name: &str) -> io::Result<bool> {
    let shared = shared_root.join(name);
    let shared_meta = match fs::symlink_metadata(&shared) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };

    let remove_shared = match &shared_meta {
        Some(meta) if meta.is_dir() => {
            if bundled_version(&shared)?.is_none() {
                return Ok(false);
            }
            true
        }
        Some(_) => return Ok(false),
        None => false,
    };

    let shared_root_norm = normalize(shared_root);
    let shared_root_canon = fs::canonicalize(shared_root).ok();
    let mut removed_any = false;

    for rel_dir in RETIRED_PROVIDER_DIRS {
        let provider_dir = home.join(rel_dir);
        let entry = provider_dir.join(name);
        let Ok(meta) = fs::symlink_metadata(&entry) else {
            continue;
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        if symlink_targets_retired(
            &entry,
            &provider_dir,
            name,
            &shared_root_norm,
            shared_root_canon.as_deref(),
        ) {
            match remove_symlink_path(&entry) {
                Ok(()) => removed_any = true,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }

    let converted_root = shared_root.join(".converted");
    for provider_entry in entries(&converted_root) {
        if !provider_entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let converted_skill = provider_entry.path().join(name);
        if fs::symlink_metadata(&converted_skill).is_ok() {
            match fs::remove_dir_all(&converted_skill) {
                Ok(()) => removed_any = true,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }

    if remove_shared {
        match fs::remove_dir_all(&shared) {
            Ok(()) => removed_any = true,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err),
        }
    }

    Ok(removed_any)
}

/// Remove retired bundled skills that MultiCC provably installed (carrying `.skill-version`)
/// along with provider symlinks pointing into them. Never deletes unmanaged user directories.
pub fn cleanup_retired_bundled(home: &Path) -> Vec<(String, io::Result<bool>)> {
    let shared_root = home.join(".agents/skills");
    RETIRED_BUNDLED_SKILLS
        .iter()
        .map(|name| {
            (
                (*name).to_owned(),
                retire_single_bundled_skill(home, &shared_root, name),
            )
        })
        .collect()
}

fn replace_bundled_skill(
    source: &Path,
    dest: &Path,
    work: &Path,
    version: u64,
) -> io::Result<bool> {
    fs::create_dir_all(work)?;
    if !fs::symlink_metadata(work)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid skill staging directory",
        ));
    }
    let previous = work.join("previous");
    let next = work.join("next");
    let mut existing = match fs::symlink_metadata(dest) {
        Ok(metadata) => Some(metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    if previous.try_exists()? && existing.is_none() {
        if !fs::symlink_metadata(&previous)?.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid previous bundled skill",
            ));
        }
        fs::rename(&previous, dest)?;
        existing = Some(fs::symlink_metadata(dest)?);
    }
    let install = match &existing {
        Some(metadata) if metadata.is_dir() => {
            let Some(current) = bundled_version(dest)? else {
                return Ok(false);
            };
            current != version
        }
        Some(_) => return Ok(false),
        None => true,
    };
    for path in [&previous, &next] {
        if path.try_exists()? {
            fs::remove_dir_all(path)?;
        }
    }
    if !install {
        return Ok(false);
    }
    copy_bundled_tree(source, &next)?;
    #[cfg(unix)]
    make_bundled_scripts_executable(&next)?;
    if existing.is_some() {
        fs::rename(dest, &previous)?;
    }
    if let Err(error) = fs::rename(&next, dest) {
        if existing.is_some() {
            fs::rename(&previous, dest)?;
        }
        return Err(error);
    }
    if existing.is_some() {
        fs::remove_dir_all(previous)?;
    }
    Ok(true)
}

/// Publish complete, versioned bundled skills into the shared user directory.
pub fn install_bundled(package: &Path, home: &Path) -> io::Result<Vec<(String, io::Result<bool>)>> {
    let _ = cleanup_retired_bundled(home);
    let source = package.join("skills");
    if !source.try_exists()? {
        return Ok(Vec::new());
    }
    let shared = home.join(".agents/skills");
    let updates = shared.join(BUNDLED_UPDATES);
    fs::create_dir_all(&updates)?;
    if !fs::symlink_metadata(&updates)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid bundled skill update directory",
        ));
    }
    let _lock = crate::provider_store::lock(&updates.join("install")).map_err(io::Error::other)?;
    let mut report = Vec::new();
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with('.') || !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path();
        if !path.join("SKILL.md").is_file() {
            continue;
        }
        let install = || {
            let Some(version) = bundled_version(&path)? else {
                return Ok(false);
            };
            replace_bundled_skill(&path, &shared.join(&name), &updates.join(&name), version)
        };
        report.push((name.to_string_lossy().into_owned(), install()));
    }
    Ok(report)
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
            && !["node_modules", ".git", ".converted", BUNDLED_UPDATES]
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(1);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "multicc-core-skills-test-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp test dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_skill(root: &Path, name: &str, body: &str, version: Option<&str>) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).expect("create skill dir");
        fs::write(dir.join("SKILL.md"), body).expect("write SKILL.md");
        if let Some(ver) = version {
            fs::write(dir.join(".skill-version"), ver).expect("write .skill-version");
        }
        dir
    }

    #[test]
    fn cleanup_retired_bundled_removes_managed_and_symlinks_only() {
        let tmp = TestDir::new("retire-managed");
        let home = tmp.path();
        let shared_root = home.join(".agents/skills");
        let shared = write_skill(
            &shared_root,
            "computer-use",
            "---\nname: computer-use\ndescription: old\n---\n",
            Some("1"),
        );
        let converted = shared_root.join(".converted/codex/computer-use");
        fs::create_dir_all(&converted).expect("create converted dir");
        fs::write(converted.join("SKILL.md"), "converted").expect("write converted SKILL.md");

        let claude_dir = home.join(".claude/skills");
        let codex_dir = home.join(".codex/skills");
        let hermes_dir = home.join(".hermes/skills");
        fs::create_dir_all(&claude_dir).expect("create claude dir");
        fs::create_dir_all(&codex_dir).expect("create codex dir");
        fs::create_dir_all(&hermes_dir).expect("create hermes dir");

        // User-authored real directory in hermes must survive.
        let hermes_user = write_skill(
            &hermes_dir,
            "computer-use",
            "---\nname: computer-use\ndescription: user local\n---\n",
            None,
        );

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&shared, claude_dir.join("computer-use"))
                .expect("symlink claude");
            std::os::unix::fs::symlink(&converted, codex_dir.join("computer-use"))
                .expect("symlink codex");
        }

        let report = cleanup_retired_bundled(home);
        assert_eq!(report.len(), RETIRED_BUNDLED_SKILLS.len());
        assert!(matches!(
            report.iter().find(|(n, _)| n == "computer-use"),
            Some((_, Ok(true)))
        ));
        assert!(!shared.exists(), "managed retired shared skill removed");
        assert!(
            !converted.exists(),
            "converted cache for retired skill removed"
        );
        #[cfg(unix)]
        {
            assert!(
                fs::symlink_metadata(claude_dir.join("computer-use")).is_err(),
                "claude symlink to retired skill removed"
            );
            assert!(
                fs::symlink_metadata(codex_dir.join("computer-use")).is_err(),
                "codex symlink to converted retired skill removed"
            );
        }
        assert!(
            hermes_user.join("SKILL.md").is_file(),
            "unmanaged user directory in provider must survive"
        );

        // Second call is idempotent.
        let second = cleanup_retired_bundled(home);
        assert!(matches!(
            second.iter().find(|(n, _)| n == "computer-use"),
            Some((_, Ok(false)))
        ));
    }

    #[test]
    fn cleanup_retired_bundled_preserves_unmanaged_user_dir() {
        let tmp = TestDir::new("retire-unmanaged");
        let home = tmp.path();
        let shared_root = home.join(".agents/skills");
        let shared = write_skill(
            &shared_root,
            "computer-use",
            "---\nname: computer-use\ndescription: user custom\n---\n",
            None,
        );
        let claude_dir = home.join(".claude/skills");
        fs::create_dir_all(&claude_dir).expect("create claude dir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&shared, claude_dir.join("computer-use"))
            .expect("symlink claude");

        let report = cleanup_retired_bundled(home);
        assert!(matches!(
            report.iter().find(|(n, _)| n == "computer-use"),
            Some((_, Ok(false)))
        ));
        assert!(shared.join("SKILL.md").is_file(), "unmanaged user dir kept");
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(claude_dir.join("computer-use")).is_ok(),
            "symlink to unmanaged user dir kept"
        );
    }

    #[test]
    fn install_bundled_preserves_unmanaged_and_sets_exec_bits() {
        let tmp = TestDir::new("install-bundled");
        let pkg = tmp.path().join("pkg");
        let home = tmp.path().join("home");
        let bundled_root = pkg.join("skills");
        let shared_root = home.join(".agents/skills");

        let demo = write_skill(
            &bundled_root,
            "demo-skill",
            "---\nname: demo-skill\ndescription: demo\n---\n",
            Some("2"),
        );
        fs::create_dir_all(demo.join("bin")).expect("create bin");
        fs::create_dir_all(demo.join("scripts")).expect("create scripts");
        fs::write(demo.join("bin/helper"), "echo helper").expect("write bin");
        fs::write(demo.join("scripts/run.sh"), "#!/bin/sh\necho hi\n").expect("write run.sh");
        fs::write(demo.join("scripts/data.txt"), "plain data\n").expect("write data.txt");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [
                demo.join("bin/helper"),
                demo.join("scripts/run.sh"),
                demo.join("scripts/data.txt"),
            ] {
                fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            }
        }

        write_skill(
            &bundled_root,
            "user-owned",
            "---\nname: user-owned\ndescription: bundled\n---\nbundled",
            Some("1"),
        );
        let existing_user = write_skill(
            &shared_root,
            "user-owned",
            "---\nname: user-owned\ndescription: mine\n---\nuser content",
            None,
        );

        let report = install_bundled(&pkg, &home).expect("install_bundled");
        assert!(matches!(
            report.iter().find(|(n, _)| n == "demo-skill"),
            Some((_, Ok(true)))
        ));
        assert!(matches!(
            report.iter().find(|(n, _)| n == "user-owned"),
            Some((_, Ok(false)))
        ));
        assert!(
            fs::read_to_string(existing_user.join("SKILL.md"))
                .expect("read user SKILL.md")
                .contains("user content"),
            "user skill without .skill-version must not be overwritten"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let installed_demo = shared_root.join("demo-skill");
            let bin_mode = fs::metadata(installed_demo.join("bin/helper"))
                .expect("stat bin")
                .permissions()
                .mode();
            let sh_mode = fs::metadata(installed_demo.join("scripts/run.sh"))
                .expect("stat run.sh")
                .permissions()
                .mode();
            let data_mode = fs::metadata(installed_demo.join("scripts/data.txt"))
                .expect("stat data.txt")
                .permissions()
                .mode();
            assert_eq!(bin_mode & 0o777, 0o755, "bin/* should be 0o755");
            assert_eq!(sh_mode & 0o777, 0o755, "#! scripts/* should be 0o755");
            assert_eq!(
                data_mode & 0o111,
                0,
                "non-shebang data file should stay non-exec"
            );
        }
    }
}
