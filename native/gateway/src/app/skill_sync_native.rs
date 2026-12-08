//! Native cross-CLI skill synchronization for `--no-node` standalone mode.
//!
//! Distributes bundled skills (`<package_root>/skills/<name>`) into the shared
//! directory (`~/.agents/skills`) and links them safely into each standard CLI
//! skills directory without clobbering user-authored local overrides.

use super::{now_ms, App};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, UNIX_EPOCH},
};

struct TargetSpec {
    name: &'static str,
    rel_path: &'static str,
    protected: &'static [&'static str],
}

const TARGETS: &[TargetSpec] = &[
    TargetSpec {
        name: "claude",
        rel_path: ".claude/skills",
        protected: &[],
    },
    TargetSpec {
        name: "codex",
        rel_path: ".codex/skills",
        protected: &[".system"],
    },
    TargetSpec {
        name: "hermes",
        rel_path: ".hermes/skills",
        protected: &[],
    },
    TargetSpec {
        name: "agy",
        rel_path: ".gemini/config/skills",
        protected: &[],
    },
    TargetSpec {
        name: "gemini",
        rel_path: ".gemini/skills",
        protected: &[],
    },
];

const PERIODIC_INTERVAL_SECS: u64 = 300;
const CHANGE_POLL_INTERVAL_SECS: u64 = 15;
const INITIAL_DELAY_SECS: u64 = 5;
const CONVERTED_DIR: &str = ".converted";
const CONVERTER_VERSION: &str = "1";
const HELPER_SUBDIRS: &[&str] = &["bin", "scripts", "lib", "references"];

#[derive(Clone, Default)]
struct ProviderStats {
    dir: String,
    exists: bool,
    linked: usize,
    skipped: usize,
    converted: usize,
}

#[derive(Clone, Default)]
struct SyncSnapshot {
    ts: Option<i64>,
    shared_skill_names: Vec<String>,
    link_count: usize,
    skip_count: usize,
    conv_count: usize,
    reverse_import_count: usize,
    bundled_install_count: usize,
    providers: Vec<(String, ProviderStats)>,
    warnings: Vec<String>,
    error: Option<String>,
}

impl SyncSnapshot {
    fn to_json(&self, running: bool) -> Value {
        let mut providers_map = Map::new();
        let mut targets_list = Vec::with_capacity(self.providers.len());
        for (name, stats) in &self.providers {
            providers_map.insert(
                name.clone(),
                json!({
                    "linked": stats.linked,
                    "skipped": stats.skipped,
                    "converted": stats.converted,
                    "dir": stats.dir,
                    "exists": stats.exists,
                }),
            );
            targets_list.push(json!({
                "name": name,
                "dir": stats.dir,
                "exists": stats.exists,
                "linked": stats.linked,
                "skipped": stats.skipped,
                "converted": stats.converted,
            }));
        }
        let skills_count = self.shared_skill_names.len();
        let last_result = self.ts.map(|ts| {
            json!({
                "ts": ts,
                "linkCount": self.link_count,
                "skipCount": self.skip_count,
                "convCount": self.conv_count,
                "reverseImportCount": self.reverse_import_count,
                "bundledInstallCount": self.bundled_install_count,
                "skillsCount": skills_count,
                "warnings": self.warnings,
                "error": self.error,
            })
        });
        json!({
            "running": running,
            "ts": self.ts,
            "lastRunAt": self.ts,
            "lastResult": last_result,
            "sharedSkillCount": skills_count,
            "skillsCount": skills_count,
            "sharedSkillNames": self.shared_skill_names,
            "linkCount": self.link_count,
            "skipCount": self.skip_count,
            "convCount": self.conv_count,
            "reverseImportCount": self.reverse_import_count,
            "bundledInstallCount": self.bundled_install_count,
            "providers": providers_map,
            "targets": targets_list,
            "aiQueue": {
                "queueLength": 0,
                "items": [],
                "timerActive": false,
                "mode": "mechanical_only",
                "supported": false,
                "retired": true,
            },
            "warnings": self.warnings,
            "error": self.error,
        })
    }
}

#[derive(Default)]
struct SyncRuntime {
    running: bool,
    last: Option<SyncSnapshot>,
}

fn registry() -> &'static Mutex<HashMap<PathBuf, SyncRuntime>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, SyncRuntime>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn shared_skills_dir(home: &Path) -> PathBuf {
    home.join(".agents").join("skills")
}

fn read_skill_version(dir: &Path) -> Option<i64> {
    let raw = fs::read_to_string(dir.join(".skill-version")).ok()?;
    let trimmed = raw.trim();
    let parsed = trimmed.parse::<i64>().ok()?;
    (parsed >= 0).then_some(parsed)
}

fn is_skill_dir(path: &Path) -> bool {
    path.is_dir() && path.join("SKILL.md").is_file()
}

fn list_shared_skills(shared_dir: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(shared_dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_skill_dir(&entry.path()) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(&src_path)?;
                std::os::unix::fs::symlink(&target, &dst_path)?;
            }
            #[cfg(windows)]
            {
                if src_path.is_dir() {
                    copy_dir_recursive(&src_path, &dst_path)?;
                } else {
                    fs::copy(&src_path, &dst_path)?;
                }
            }
        } else if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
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

fn link_or_copy_skill(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(src, dst) {
            Ok(()) => Ok(()),
            Err(_) => copy_dir_recursive(src, dst),
        }
    }
}

fn needs_mechanical_conversion(target_name: &str) -> bool {
    matches!(target_name, "codex" | "hermes")
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn skill_source_fingerprint(src_dir: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let skill_md = fs::read(src_dir.join("SKILL.md"))?;
    hasher.update((skill_md.len() as u64).to_le_bytes());
    hasher.update(&skill_md);
    if let Ok(version) = fs::read(src_dir.join(".skill-version")) {
        hasher.update(b"ver:");
        hasher.update((version.len() as u64).to_le_bytes());
        hasher.update(&version);
    }
    Ok(hex_encode(&hasher.finalize()))
}

fn converted_cache_dir(shared_dir: &Path, target_name: &str, skill_name: &str) -> PathBuf {
    shared_dir
        .join(CONVERTED_DIR)
        .join(target_name)
        .join(skill_name)
}

fn is_conversion_fresh(cache_dir: &Path, expected_hash: &str) -> bool {
    if !cache_dir.join("SKILL.md").is_file() {
        return false;
    }
    let ver_ok = fs::read_to_string(cache_dir.join(".converter-version"))
        .ok()
        .is_some_and(|v| v.trim() == CONVERTER_VERSION);
    if !ver_ok {
        return false;
    }
    fs::read_to_string(cache_dir.join(".source-hash"))
        .ok()
        .is_some_and(|h| h.trim() == expected_hash)
}

fn is_safe_relative_path(rel: &str) -> bool {
    let path = Path::new(rel);
    !rel.is_empty()
        && !path.is_absolute()
        && path.components().all(|c| matches!(c, Component::Normal(_)))
}

fn write_converted_skill(
    src_dir: &Path,
    cache_dir: &Path,
    files: &Map<String, Value>,
    source_hash: &str,
) -> io::Result<()> {
    let parent = cache_dir.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "invalid converted cache path")
    })?;
    fs::create_dir_all(parent)?;
    let skill_name = cache_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("skill");
    let staging = parent.join(format!(".tmp-{skill_name}"));
    let previous = parent.join(format!(".prev-{skill_name}"));
    for tmp in [&staging, &previous] {
        if fs::symlink_metadata(tmp).is_ok() {
            let _ = fs::remove_dir_all(tmp);
        }
    }

    fs::create_dir_all(&staging)?;
    let write_res = (|| -> io::Result<()> {
        for (rel_path, value) in files {
            let Some(content) = value.as_str() else {
                continue;
            };
            if !is_safe_relative_path(rel_path) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("unsafe converted relative path: {rel_path}"),
                ));
            }
            let out_path = staging.join(rel_path);
            if let Some(out_parent) = out_path.parent() {
                fs::create_dir_all(out_parent)?;
            }
            fs::write(&out_path, content)?;
        }
        for sub in HELPER_SUBDIRS {
            let sub_src = src_dir.join(sub);
            if sub_src.is_dir() {
                copy_dir_recursive(&sub_src, &staging.join(sub))?;
            }
        }
        multicc_core::skills::ensure_scripts_executable(&staging)?;
        fs::write(staging.join(".converter-version"), CONVERTER_VERSION)?;
        fs::write(staging.join(".source-hash"), source_hash)?;
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let had_existing = fs::symlink_metadata(cache_dir).is_ok();
    if had_existing {
        fs::rename(cache_dir, &previous)?;
    }
    if let Err(err) = fs::rename(&staging, cache_dir) {
        let _ = fs::remove_dir_all(&staging);
        if had_existing {
            let _ = fs::rename(&previous, cache_dir);
        }
        return Err(err);
    }
    if had_existing {
        let _ = fs::remove_dir_all(&previous);
    }
    Ok(())
}

/// Returns `(link_source, converted_now)`.
fn ensure_converted_target(
    shared_dir: &Path,
    target_name: &str,
    skill_name: &str,
    src_dir: &Path,
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> (PathBuf, bool) {
    if !needs_mechanical_conversion(target_name) {
        return (src_dir.to_path_buf(), false);
    }
    let cache_dir = converted_cache_dir(shared_dir, target_name, skill_name);
    let fingerprint = match skill_source_fingerprint(src_dir) {
        Ok(fp) => fp,
        Err(err) => {
            warnings.push(format!("读取技能 {skill_name} 失败: {err}"));
            return (src_dir.to_path_buf(), false);
        }
    };
    if is_conversion_fresh(&cache_dir, &fingerprint) {
        return (cache_dir, false);
    }
    if dry_run {
        return (cache_dir, true);
    }
    match multicc_core::skill_converter::files::mechanical(src_dir, target_name) {
        Ok(Some(files)) => match write_converted_skill(src_dir, &cache_dir, &files, &fingerprint) {
            Ok(()) => (cache_dir, true),
            Err(err) => {
                warnings.push(format!("转换技能 {target_name}/{skill_name} 失败: {err}"));
                (src_dir.to_path_buf(), false)
            }
        },
        Ok(None) => (src_dir.to_path_buf(), false),
        Err(err) => {
            warnings.push(format!("转换技能 {target_name}/{skill_name} 失败: {err}"));
            (src_dir.to_path_buf(), false)
        }
    }
}

fn import_provider_skills(
    home_dir: &Path,
    shared_dir: &Path,
    dry_run: bool,
    warnings: &mut Vec<String>,
) -> usize {
    let mut imported = 0usize;
    let mut planned_dry_run = HashSet::new();

    for target in TARGETS {
        let target_dir = home_dir.join(target.rel_path);
        let Ok(entries) = fs::read_dir(&target_dir) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                if name.starts_with('.') {
                    return None;
                }
                Some(name)
            })
            .collect();
        names.sort();

        for name in names {
            if target.protected.contains(&name.as_str()) {
                continue;
            }
            let src_path = target_dir.join(&name);
            let Ok(meta) = fs::symlink_metadata(&src_path) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.is_dir() {
                continue;
            }
            if !src_path.join("SKILL.md").is_file() {
                continue;
            }
            if multicc_core::skills::RETIRED_BUNDLED_SKILLS.contains(&name.as_str())
                && read_skill_version(&src_path).is_some()
            {
                continue;
            }
            let dest_path = shared_dir.join(&name);
            if fs::symlink_metadata(&dest_path).is_ok() {
                continue;
            }
            if dry_run {
                if planned_dry_run.insert(name) {
                    imported += 1;
                }
                continue;
            }

            if let Err(err) = fs::create_dir_all(shared_dir) {
                warnings.push(format!("无法创建共享技能目录: {err}"));
                return imported;
            }

            let staging = shared_dir.join(format!(".multicc-import-tmp-{name}"));
            if fs::symlink_metadata(&staging).is_ok() {
                let _ = fs::remove_dir_all(&staging);
            }
            if let Err(err) = copy_dir_recursive(&src_path, &staging) {
                let _ = fs::remove_dir_all(&staging);
                warnings.push(format!("反向导入 {}/{name} 失败: {err}", target.name));
                continue;
            }
            if let Err(err) = fs::rename(&staging, &dest_path) {
                let _ = fs::remove_dir_all(&staging);
                warnings.push(format!("反向导入 {}/{name} 失败: {err}", target.name));
                continue;
            }

            let backup = target_dir.join(format!(".multicc-import-backup-{name}"));
            if fs::symlink_metadata(&backup).is_ok() {
                let _ = fs::remove_dir_all(&backup);
            }
            if let Err(err) = fs::rename(&src_path, &backup) {
                warnings.push(format!(
                    "反向导入 {}/{name} 已复制到共享目录，但无法替换原目录: {err}",
                    target.name
                ));
                imported += 1;
                continue;
            }

            match link_or_copy_skill(&dest_path, &src_path) {
                Ok(()) => {
                    let _ = fs::remove_dir_all(&backup);
                }
                Err(err) => {
                    let _ = fs::rename(&backup, &src_path);
                    warnings.push(format!(
                        "反向导入 {}/{name} 创建符号链接失败，已保留原目录: {err}",
                        target.name
                    ));
                }
            }
            imported += 1;
        }
    }

    imported
}

fn perform_sync(package_root: &Path, home_dir: &Path, dry_run: bool) -> SyncSnapshot {
    let shared_dir = shared_skills_dir(home_dir);
    let mut warnings = Vec::new();
    let mut bundled_install_count = 0usize;

    if !dry_run {
        for (name, res) in multicc_core::skills::cleanup_retired_bundled(home_dir) {
            if let Err(err) = res {
                warnings.push(format!("清理已退役内置技能 {name} 失败: {err}"));
            }
        }
        match multicc_core::skills::install_bundled(package_root, home_dir) {
            Ok(report) => {
                for (name, res) in report {
                    match res {
                        Ok(true) => bundled_install_count += 1,
                        Ok(false) => {}
                        Err(err) => warnings.push(format!("安装内置技能 {name} 失败: {err}")),
                    }
                }
            }
            Err(err) => warnings.push(format!("安装内置技能失败: {err}")),
        }
    }

    let reverse_import_count =
        import_provider_skills(home_dir, &shared_dir, dry_run, &mut warnings);
    let skill_names = list_shared_skills(&shared_dir);

    let mut providers = Vec::with_capacity(TARGETS.len());
    let mut total_linked = 0usize;
    let mut total_skipped = 0usize;
    let mut total_converted = 0usize;

    for target in TARGETS {
        let target_dir = home_dir.join(target.rel_path);
        let mut stats = ProviderStats {
            dir: target_dir.to_string_lossy().into_owned(),
            exists: target_dir.is_dir(),
            linked: 0,
            skipped: 0,
            converted: 0,
        };

        if !dry_run && !skill_names.is_empty() {
            if let Err(err) = fs::create_dir_all(&target_dir) {
                warnings.push(format!("无法创建 {} 技能目录: {err}", target.name));
                providers.push((target.name.to_owned(), stats));
                continue;
            }
            stats.exists = target_dir.is_dir();
        }

        for name in &skill_names {
            if target.protected.contains(&name.as_str()) {
                continue;
            }
            let src = shared_dir.join(name);
            let (link_source, converted) = ensure_converted_target(
                &shared_dir,
                target.name,
                name,
                &src,
                dry_run,
                &mut warnings,
            );
            if converted {
                stats.converted += 1;
            }
            let dst = target_dir.join(name);

            match fs::symlink_metadata(&dst) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let same = fs::canonicalize(&dst)
                        .ok()
                        .zip(fs::canonicalize(&link_source).ok())
                        .is_some_and(|(a, b)| a == b);
                    if same {
                        continue;
                    }
                    if dry_run {
                        stats.linked += 1;
                        continue;
                    }
                    let _ = remove_symlink_path(&dst);
                    match link_or_copy_skill(&link_source, &dst) {
                        Ok(()) => stats.linked += 1,
                        Err(err) => {
                            stats.skipped += 1;
                            warnings.push(format!("链接 {}/{name} 失败: {err}", target.name));
                        }
                    }
                }
                Ok(meta) => {
                    // Preserve any user-authored directory/file that was not managed by MultiCC.
                    let managed = meta.is_dir() && read_skill_version(&dst).is_some();
                    if !managed {
                        stats.skipped += 1;
                        warnings.push(format!(
                            "{}/{name}: 已存在本地覆盖目录，保留未改",
                            target.name
                        ));
                        continue;
                    }
                    if dry_run {
                        stats.linked += 1;
                        continue;
                    }
                    if let Err(err) = fs::remove_dir_all(&dst) {
                        stats.skipped += 1;
                        warnings.push(format!("替换旧技能目录 {}/{name} 失败: {err}", target.name));
                        continue;
                    }
                    match link_or_copy_skill(&link_source, &dst) {
                        Ok(()) => stats.linked += 1,
                        Err(err) => {
                            stats.skipped += 1;
                            warnings.push(format!("链接 {}/{name} 失败: {err}", target.name));
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    if dry_run {
                        stats.linked += 1;
                        continue;
                    }
                    match link_or_copy_skill(&link_source, &dst) {
                        Ok(()) => stats.linked += 1,
                        Err(err) => {
                            stats.skipped += 1;
                            warnings.push(format!("链接 {}/{name} 失败: {err}", target.name));
                        }
                    }
                }
                Err(err) => {
                    stats.skipped += 1;
                    warnings.push(format!("检查 {}/{name} 失败: {err}", target.name));
                }
            }
        }

        total_linked += stats.linked;
        total_skipped += stats.skipped;
        total_converted += stats.converted;
        providers.push((target.name.to_owned(), stats));
    }

    SyncSnapshot {
        ts: Some(now_ms()),
        shared_skill_names: skill_names,
        link_count: total_linked,
        skip_count: total_skipped,
        conv_count: total_converted,
        reverse_import_count,
        bundled_install_count,
        providers,
        warnings,
        error: None,
    }
}

fn initial_snapshot(home_dir: &Path) -> SyncSnapshot {
    let shared_dir = shared_skills_dir(home_dir);
    let skill_names = list_shared_skills(&shared_dir);
    let providers = TARGETS
        .iter()
        .map(|target| {
            let dir = home_dir.join(target.rel_path);
            (
                target.name.to_owned(),
                ProviderStats {
                    dir: dir.to_string_lossy().into_owned(),
                    exists: dir.is_dir(),
                    linked: 0,
                    skipped: 0,
                    converted: 0,
                },
            )
        })
        .collect();
    SyncSnapshot {
        ts: None,
        shared_skill_names: skill_names,
        providers,
        ..SyncSnapshot::default()
    }
}

/// Returns the latest skill-sync snapshot (or a fresh read-only scan if sync has not run yet).
pub async fn status(app: &Arc<App>) -> Value {
    let key = app.home_dir.clone();
    let cached = {
        let map = registry().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&key).map(|rt| (rt.running, rt.last.clone()))
    };
    if let Some((running, Some(snapshot))) = cached {
        return snapshot.to_json(running);
    }
    let running = cached.map(|(r, _)| r).unwrap_or(false);
    let home = app.home_dir.clone();
    let snapshot = tokio::task::spawn_blocking(move || initial_snapshot(&home))
        .await
        .unwrap_or_default();
    snapshot.to_json(running)
}

/// Executes a skill sync from `~/.agents/skills` (and bundled skills) to all CLI skill directories.
pub async fn run(app: &Arc<App>, body: &Value) -> Result<Value, String> {
    let key = app.home_dir.clone();
    {
        let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
        let rt = map.entry(key.clone()).or_default();
        if rt.running {
            return Err("SKILL_SYNC_RUNNING".to_owned());
        }
        rt.running = true;
    }

    let dry_run = body.get("dryRun").and_then(Value::as_bool).unwrap_or(false);
    let package_root = app.package_root.clone();
    let home_dir = app.home_dir.clone();
    let outcome =
        tokio::task::spawn_blocking(move || perform_sync(&package_root, &home_dir, dry_run)).await;

    match outcome {
        Ok(snapshot) => {
            let result = snapshot.to_json(false);
            let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
            let rt = map.entry(key).or_default();
            rt.running = false;
            if !dry_run {
                rt.last = Some(snapshot);
            }
            Ok(result)
        }
        Err(err) => {
            let msg = format!("skill sync panicked: {err}");
            let mut map = registry().lock().unwrap_or_else(|e| e.into_inner());
            let rt = map.entry(key).or_default();
            rt.running = false;
            if let Some(last) = rt.last.as_mut() {
                last.error = Some(msg.clone());
            }
            Err(msg)
        }
    }
}

fn mtime_nanos(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn hash_skill_dir_state(hasher: &mut Sha256, dir: &Path) {
    match fs::metadata(dir) {
        Ok(meta) if meta.is_dir() => {
            hasher.update([1u8]);
            hasher.update(mtime_nanos(&meta).to_le_bytes());
            let mut names: Vec<String> = fs::read_dir(dir)
                .into_iter()
                .flatten()
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name().to_str()?.to_owned();
                    if name.starts_with('.') {
                        return None;
                    }
                    Some(name)
                })
                .collect();
            names.sort();
            hasher.update((names.len() as u64).to_le_bytes());
            for name in names {
                hasher.update((name.len() as u64).to_le_bytes());
                hasher.update(name.as_bytes());
                let path = dir.join(&name);
                if let Ok(entry_meta) = fs::symlink_metadata(&path) {
                    let kind = if entry_meta.file_type().is_symlink() {
                        1u8
                    } else if entry_meta.is_dir() {
                        2u8
                    } else {
                        3u8
                    };
                    hasher.update([kind]);
                    hasher.update(mtime_nanos(&entry_meta).to_le_bytes());
                } else {
                    hasher.update([0u8]);
                }
                let skill_md = path.join("SKILL.md");
                if let Ok(md_meta) = fs::metadata(&skill_md) {
                    hasher.update([1u8]);
                    hasher.update(md_meta.len().to_le_bytes());
                    hasher.update(mtime_nanos(&md_meta).to_le_bytes());
                } else {
                    hasher.update([0u8]);
                }
            }
        }
        _ => {
            hasher.update([0u8]);
        }
    }
}

fn skills_dir_signature(home_dir: &Path) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hash_skill_dir_state(&mut hasher, &shared_skills_dir(home_dir));
    for target in TARGETS {
        hash_skill_dir_state(&mut hasher, &home_dir.join(target.rel_path));
    }
    let mut digest = [0u8; 32];
    digest.copy_from_slice(&hasher.finalize());
    digest
}

async fn skills_dir_signature_async(home_dir: PathBuf) -> [u8; 32] {
    tokio::task::spawn_blocking(move || skills_dir_signature(&home_dir))
        .await
        .unwrap_or([0u8; 32])
}

/// Periodic skill sync loop with fast change detection for `--no-node` daemon startup.
pub async fn run_periodic_loop(app: Arc<App>) {
    tokio::time::sleep(Duration::from_secs(INITIAL_DELAY_SECS)).await;
    let _ = run(&app, &json!({})).await;
    let mut last_sig = skills_dir_signature_async(app.home_dir.clone()).await;
    let mut last_sync = tokio::time::Instant::now();

    loop {
        tokio::time::sleep(Duration::from_secs(CHANGE_POLL_INTERVAL_SECS)).await;
        let current_sig = skills_dir_signature_async(app.home_dir.clone()).await;
        let due_full_sync = last_sync.elapsed() >= Duration::from_secs(PERIODIC_INTERVAL_SECS);
        if current_sig != last_sig || due_full_sync {
            let _ = run(&app, &json!({})).await;
            last_sig = skills_dir_signature_async(app.home_dir.clone()).await;
            last_sync = tokio::time::Instant::now();
        }
    }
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
                "multicc-skill-sync-test-{label}-{}-{id}",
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

    fn write_skill(root: &Path, name: &str, content: &str, version: Option<&str>) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).expect("create skill dir");
        fs::write(dir.join("SKILL.md"), content).expect("write SKILL.md");
        if let Some(ver) = version {
            fs::write(dir.join(".skill-version"), ver).expect("write .skill-version");
        }
        dir
    }

    #[test]
    fn perform_sync_preserves_user_skill_without_version_marker() {
        let tmp = TestDir::new("preserve-user-skill");
        let pkg = tmp.path().join("pkg");
        let home = tmp.path().join("home");

        write_skill(
            &pkg.join("skills"),
            "shared-name",
            "---\nname: shared-name\ndescription: bundled\n---\nbundled body\n",
            Some("5"),
        );
        let user_skill = write_skill(
            &home.join(".agents/skills"),
            "shared-name",
            "---\nname: shared-name\ndescription: user\n---\nuser custom body\n",
            None,
        );

        let snap = perform_sync(&pkg, &home, false);
        assert_eq!(snap.bundled_install_count, 0);
        let content = fs::read_to_string(user_skill.join("SKILL.md")).expect("read SKILL.md");
        assert!(
            content.contains("user custom body"),
            "user skill without .skill-version must never be clobbered"
        );
        assert!(
            !user_skill.join(".skill-version").exists(),
            "user skill must not gain .skill-version"
        );
    }

    #[test]
    fn perform_sync_bundled_install_sets_exec_bits() {
        let tmp = TestDir::new("bundled-exec-bits");
        let pkg = tmp.path().join("pkg");
        let home = tmp.path().join("home");

        let src = write_skill(
            &pkg.join("skills"),
            "exec-skill",
            "---\nname: exec-skill\ndescription: has scripts\n---\nbody\n",
            Some("1"),
        );
        fs::create_dir_all(src.join("bin")).expect("create bin");
        fs::create_dir_all(src.join("scripts")).expect("create scripts");
        fs::write(src.join("bin/cli-tool"), "echo cli").expect("write bin/cli-tool");
        fs::write(src.join("scripts/run.sh"), "#!/bin/sh\necho ok\n")
            .expect("write scripts/run.sh");
        fs::write(src.join("scripts/data.txt"), "not a script\n").expect("write scripts/data.txt");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for p in [
                src.join("bin/cli-tool"),
                src.join("scripts/run.sh"),
                src.join("scripts/data.txt"),
            ] {
                fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
            }
        }

        let snap = perform_sync(&pkg, &home, false);
        assert_eq!(snap.bundled_install_count, 1);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let installed = home.join(".agents/skills/exec-skill");
            assert_eq!(
                fs::metadata(installed.join("bin/cli-tool"))
                    .expect("stat bin")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            assert_eq!(
                fs::metadata(installed.join("scripts/run.sh"))
                    .expect("stat run.sh")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            assert_eq!(
                fs::metadata(installed.join("scripts/data.txt"))
                    .expect("stat data.txt")
                    .permissions()
                    .mode()
                    & 0o111,
                0
            );

            // Converted codex copy also carries executable helpers.
            let codex_conv = home.join(".agents/skills/.converted/codex/exec-skill");
            assert_eq!(
                fs::metadata(codex_conv.join("bin/cli-tool"))
                    .expect("stat converted bin")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
            assert_eq!(
                fs::metadata(codex_conv.join("scripts/run.sh"))
                    .expect("stat converted script")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755
            );
        }
    }

    #[test]
    fn perform_sync_reverse_imports_from_claude_and_converts_targets() {
        let tmp = TestDir::new("reverse-import");
        let pkg = tmp.path().join("pkg");
        let home = tmp.path().join("home");

        let claude_custom = write_skill(
            &home.join(".claude/skills"),
            "custom-helper",
            "---\nname: custom-helper\ndescription: Custom helper skill\nallowed-tools: Bash\n---\nUse this carefully.\n",
            None,
        );
        fs::create_dir_all(claude_custom.join("references")).expect("create references");
        fs::write(claude_custom.join("references/guide.md"), "guide content").expect("write guide");

        let snap = perform_sync(&pkg, &home, false);
        assert_eq!(snap.reverse_import_count, 1);
        assert_eq!(snap.conv_count, 2, "codex and hermes conversions");

        let shared_custom = home.join(".agents/skills/custom-helper");
        assert!(shared_custom.join("SKILL.md").is_file());
        assert_eq!(
            fs::read_to_string(shared_custom.join("references/guide.md")).expect("read guide"),
            "guide content"
        );

        #[cfg(unix)]
        {
            let claude_meta = fs::symlink_metadata(&claude_custom).expect("stat claude symlink");
            assert!(
                claude_meta.file_type().is_symlink(),
                "original claude dir should be replaced by symlink"
            );
            assert_eq!(
                fs::canonicalize(&claude_custom).expect("canon claude"),
                fs::canonicalize(&shared_custom).expect("canon shared")
            );

            // Codex links to converted cache with stripped frontmatter + agents/openai.yaml.
            let codex_link = home.join(".codex/skills/custom-helper");
            let codex_conv = home.join(".agents/skills/.converted/codex/custom-helper");
            assert!(fs::symlink_metadata(&codex_link)
                .expect("stat codex")
                .file_type()
                .is_symlink());
            assert_eq!(
                fs::canonicalize(&codex_link).expect("canon codex"),
                fs::canonicalize(&codex_conv).expect("canon codex conv")
            );
            let codex_md = fs::read_to_string(codex_conv.join("SKILL.md")).expect("codex SKILL.md");
            assert!(codex_md.contains("name: custom-helper"));
            assert!(!codex_md.contains("allowed-tools"));
            assert!(codex_conv.join("agents/openai.yaml").is_file());
            assert!(codex_conv.join("references/guide.md").is_file());

            // Hermes links to converted cache with display_name + version.
            let hermes_link = home.join(".hermes/skills/custom-helper");
            let hermes_conv = home.join(".agents/skills/.converted/hermes/custom-helper");
            assert_eq!(
                fs::canonicalize(&hermes_link).expect("canon hermes"),
                fs::canonicalize(&hermes_conv).expect("canon hermes conv")
            );
            let hermes_md =
                fs::read_to_string(hermes_conv.join("SKILL.md")).expect("hermes SKILL.md");
            assert!(hermes_md.contains("display_name: Custom Helper"));
            assert!(hermes_md.contains("version: 1.0.0"));

            // Agy & Gemini link directly to shared canonical dir.
            assert_eq!(
                fs::canonicalize(home.join(".gemini/config/skills/custom-helper"))
                    .expect("canon agy"),
                fs::canonicalize(&shared_custom).expect("canon shared")
            );
            assert_eq!(
                fs::canonicalize(home.join(".gemini/skills/custom-helper")).expect("canon gemini"),
                fs::canonicalize(&shared_custom).expect("canon shared")
            );
        }

        // Second sync must be idempotent.
        let second = perform_sync(&pkg, &home, false);
        assert_eq!(second.reverse_import_count, 0);
        assert_eq!(second.conv_count, 0);
        assert_eq!(second.link_count, 0);
    }

    #[test]
    fn perform_sync_retires_managed_computer_use_and_keeps_unmanaged() {
        // Managed computer-use (with .skill-version) is retired and its symlinks removed.
        let tmp_managed = TestDir::new("retire-managed-sync");
        let pkg = tmp_managed.path().join("pkg");
        let home = tmp_managed.path().join("home");
        let retired = write_skill(
            &home.join(".agents/skills"),
            "computer-use",
            "---\nname: computer-use\ndescription: old bundled\n---\n",
            Some("2"),
        );
        let claude_dir = home.join(".claude/skills");
        fs::create_dir_all(&claude_dir).expect("create claude dir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&retired, claude_dir.join("computer-use"))
            .expect("symlink retired");

        let snap = perform_sync(&pkg, &home, false);
        assert!(!retired.exists(), "managed computer-use must be removed");
        assert!(
            fs::symlink_metadata(claude_dir.join("computer-use")).is_err(),
            "symlink to retired computer-use must be removed"
        );
        assert!(!snap.shared_skill_names.iter().any(|n| n == "computer-use"));

        // Unmanaged user computer-use (without .skill-version) is preserved.
        let tmp_user = TestDir::new("retire-user-sync");
        let pkg2 = tmp_user.path().join("pkg");
        let home2 = tmp_user.path().join("home");
        let user_cu = write_skill(
            &home2.join(".agents/skills"),
            "computer-use",
            "---\nname: computer-use\ndescription: my own\n---\nuser content\n",
            None,
        );

        let snap2 = perform_sync(&pkg2, &home2, false);
        assert!(
            user_cu.join("SKILL.md").is_file(),
            "unmanaged computer-use must be kept"
        );
        assert!(snap2.shared_skill_names.iter().any(|n| n == "computer-use"));
    }

    #[test]
    fn skills_dir_signature_detects_directory_changes() {
        let tmp = TestDir::new("dir-sig");
        let home = tmp.path();
        let sig_initial = skills_dir_signature(home);
        let sig_repeat = skills_dir_signature(home);
        assert_eq!(sig_initial, sig_repeat);

        write_skill(
            &home.join(".claude/skills"),
            "new-skill",
            "---\nname: new-skill\ndescription: test\n---\n",
            None,
        );
        let sig_after_add = skills_dir_signature(home);
        assert_ne!(sig_initial, sig_after_add);
    }

    #[test]
    fn status_json_explicitly_marks_ai_queue_as_mechanical_only_and_retired() {
        let json = SyncSnapshot::default().to_json(false);
        assert_eq!(json["aiQueue"]["queueLength"], 0);
        assert_eq!(json["aiQueue"]["timerActive"], false);
        assert_eq!(json["aiQueue"]["mode"], "mechanical_only");
        assert_eq!(json["aiQueue"]["supported"], false);
        assert_eq!(json["aiQueue"]["retired"], true);
    }
}
