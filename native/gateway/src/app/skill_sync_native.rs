//! Native cross-CLI skill synchronization for `--no-node` standalone mode.
//!
//! Distributes bundled skills (`<package_root>/skills/<name>`) into the shared
//! directory (`~/.agents/skills`) and links them safely into each standard CLI
//! skills directory without clobbering user-authored local overrides.

use super::{now_ms, App};
use serde_json::{json, Map, Value};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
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
const INITIAL_DELAY_SECS: u64 = 5;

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

fn install_bundled_skills(
    package_root: &Path,
    shared_dir: &Path,
    warnings: &mut Vec<String>,
) -> usize {
    let bundled_root = package_root.join("skills");
    let Ok(entries) = fs::read_dir(&bundled_root) else {
        return 0;
    };
    let mut installed = 0usize;
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            if name.starts_with('.') {
                return None;
            }
            entry.path().is_dir().then_some(name)
        })
        .collect();
    names.sort();

    for name in names {
        let src = bundled_root.join(&name);
        let Some(bundled_ver) = read_skill_version(&src) else {
            continue;
        };
        let dst = shared_dir.join(&name);
        let current_ver = read_skill_version(&dst);
        if current_ver.is_some_and(|v| v >= bundled_ver) {
            continue;
        }
        if let Err(err) = fs::create_dir_all(shared_dir) {
            warnings.push(format!("无法创建共享技能目录: {err}"));
            break;
        }
        if let Ok(meta) = fs::symlink_metadata(&dst) {
            let rm_res = if meta.file_type().is_symlink() || meta.is_file() {
                fs::remove_file(&dst)
            } else {
                fs::remove_dir_all(&dst)
            };
            if let Err(err) = rm_res {
                warnings.push(format!("更新内置技能 {name} 失败: {err}"));
                continue;
            }
        }
        match copy_dir_recursive(&src, &dst) {
            Ok(()) => installed += 1,
            Err(err) => warnings.push(format!("安装内置技能 {name} 失败: {err}")),
        }
    }
    installed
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

fn perform_sync(package_root: &Path, home_dir: &Path, dry_run: bool) -> SyncSnapshot {
    let shared_dir = shared_skills_dir(home_dir);
    let mut warnings = Vec::new();
    let bundled_install_count = if dry_run {
        0
    } else {
        install_bundled_skills(package_root, &shared_dir, &mut warnings)
    };
    let skill_names = list_shared_skills(&shared_dir);

    let mut providers = Vec::with_capacity(TARGETS.len());
    let mut total_linked = 0usize;
    let mut total_skipped = 0usize;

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
            let dst = target_dir.join(name);

            match fs::symlink_metadata(&dst) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let same = fs::canonicalize(&dst)
                        .ok()
                        .zip(fs::canonicalize(&src).ok())
                        .is_some_and(|(a, b)| a == b);
                    if same {
                        continue;
                    }
                    if dry_run {
                        stats.linked += 1;
                        continue;
                    }
                    let _ = fs::remove_file(&dst);
                    match link_or_copy_skill(&src, &dst) {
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
                    match link_or_copy_skill(&src, &dst) {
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
                    match link_or_copy_skill(&src, &dst) {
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
        providers.push((target.name.to_owned(), stats));
    }

    SyncSnapshot {
        ts: Some(now_ms()),
        shared_skill_names: skill_names,
        link_count: total_linked,
        skip_count: total_skipped,
        conv_count: 0,
        reverse_import_count: 0,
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

/// Periodic low-frequency skill sync loop for `--no-node` daemon startup.
pub async fn run_periodic_loop(app: Arc<App>) {
    tokio::time::sleep(Duration::from_secs(INITIAL_DELAY_SECS)).await;
    loop {
        let _ = run(&app, &json!({})).await;
        tokio::time::sleep(Duration::from_secs(PERIODIC_INTERVAL_SECS)).await;
    }
}
