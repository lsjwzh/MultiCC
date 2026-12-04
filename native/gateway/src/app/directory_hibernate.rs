//! Snapshot policy for a managed checkout about to be hibernated.
use super::{git_output, git_run};
use serde_json::{json, Value};
use std::{fs, path::Path};

pub(super) async fn snapshot(path: &Path) -> Result<Value, String> {
    for (marker, kind) in [
        ("MERGE_HEAD", "merge"),
        ("CHERRY_PICK_HEAD", "cherry_pick"),
        ("REVERT_HEAD", "revert"),
        ("BISECT_START", "bisect"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("sequencer", "sequencer"),
    ] {
        let flag = git_run(path, &["rev-parse", "--git-path", marker]).await?;
        if tokio::fs::try_exists(path.join(flag.trim_end_matches(['\r', '\n'])))
            .await
            .map_err(|err| err.to_string())?
        {
            return Err(format!("HIBERNATE_GIT_OPERATION_ACTIVE: {kind}"));
        }
    }

    let ignored = git_output(
        path,
        &[
            "ls-files",
            "--others",
            "--ignored",
            "--exclude-standard",
            "-z",
            "--directory",
        ],
    )
    .await?;
    let root = path.to_owned();
    let removed = tokio::task::spawn_blocking(move || ignored_manifest(&root, &ignored))
        .await
        .map_err(|err| err.to_string())??;
    git_run(path, &["add", "-A"]).await?;
    let committed = !git_output(path, &["diff", "--cached", "--name-only", "-z", "--"])
        .await?
        .is_empty();
    if committed {
        git_run(
            path,
            &[
                "commit",
                "-m",
                "chore(workspace): save changes before hibernation",
            ],
        )
        .await?;
    }
    if !git_run(path, &["status", "--porcelain", "--ignore-submodules=none"])
        .await?
        .is_empty()
    {
        return Err("HIBERNATE_SNAPSHOT_DIRTY: worktree remained dirty after snapshot".into());
    }
    Ok(json!({"ok":true, "detached":true, "committed":committed, "removedUnknownIgnored":removed}))
}

fn ignored_manifest(root: &Path, raw: &[u8]) -> Result<Vec<Value>, String> {
    let text = std::str::from_utf8(raw).map_err(|_| "HIBERNATE_CACHE_PATH_INVALID")?;
    let mut removed = Vec::new();
    let mut unknown = 0usize;
    for name in text.split_terminator('\0') {
        if !safe_relative(name)
            || !Path::new(name)
                .components()
                .any(|c| matches!(c, std::path::Component::Normal(_)))
        {
            return Err("HIBERNATE_CACHE_PATH_INVALID: ignored cache path escaped worktree".into());
        }
        if !reclaimable(name) {
            unknown += 1;
            if removed.len() < 64 {
                removed.push(manifest(root, name));
            }
        }
    }
    if unknown > 64 {
        removed.push(json!({"path":format!("…and {} more",unknown-64),
            "bytes":0,"mtime":null,"truncated":true}));
    }
    Ok(removed)
}

fn safe_relative(path: &str) -> bool {
    let name = path.replace('\\', "/");
    !name.is_empty()
        && !name.starts_with('/')
        && !Path::new(path).is_absolute()
        && !name.split('/').any(|part| part == "..")
}

fn reclaimable(relative: &str) -> bool {
    const DIRS: &[&str] = &[
        "node_modules",
        ".dart_tool",
        "build",
        ".gradle",
        "logs",
        ".journal",
        "app/node_modules",
        "app/.dart_tool",
        "app/build",
        "app/.gradle",
        "android/.gradle",
        "app/android/.gradle",
        "app/ios/Flutter/ephemeral",
    ];
    const FILES: &[&str] = &[
        "app/.flutter-plugins-dependencies",
        "app/android/local.properties",
        "app/ios/Flutter/Generated.xcconfig",
        "app/ios/Flutter/flutter_export_environment.sh",
        "app/android/app/src/main/java/io/flutter/plugins/GeneratedPluginRegistrant.java",
        "app/ios/Runner/GeneratedPluginRegistrant.h",
        "app/ios/Runner/GeneratedPluginRegistrant.m",
    ];
    let name = relative.replace('\\', "/");
    let name = name.strip_prefix("./").unwrap_or(&name);
    if !safe_relative(name) {
        return false;
    }
    if name == ".DS_Store"
        || name.ends_with("/.DS_Store")
        || FILES.contains(&name)
        || DIRS.iter().any(|d| {
            name == *d
                || name
                    .strip_prefix(d)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    {
        return true;
    }
    // The previous APK pattern also accepted mixed-case app/build components.
    let lower = name.to_ascii_lowercase();
    if let Some(file) = lower.strip_prefix("app/build/app/outputs/flutter-apk/") {
        if file.len() > 4 && !file.contains('/') && file.ends_with(".apk") {
            return true;
        }
    }
    let mut rest = lower.strip_prefix("app/").unwrap_or(&lower);
    while let Some((_, tail)) = rest
        .strip_prefix("build/")
        .and_then(|p| p.split_once('/'))
        .filter(|(part, _)| !part.is_empty())
    {
        rest = tail;
    }
    !rest.contains('/') && rest.starts_with("multicc") && rest.ends_with(".apk")
}

fn manifest(root: &Path, relative: &str) -> Value {
    let target = root.join(relative.trim_end_matches('/'));
    let Ok(meta) = fs::symlink_metadata(&target) else {
        return json!({"path":relative,"bytes":0,"mtime":null});
    };
    let mtime = meta.modified().ok().and_then(|time| {
        let millis = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as f64;
        multicc_core::js::date_to_iso_string(millis)
    });
    if !meta.is_dir() {
        return json!({"path":relative,"bytes":meta.len(),"mtime":mtime});
    }
    let mut stack = vec![target];
    let (mut bytes, mut files, mut truncated) = (0u64, 0usize, false);
    'scan: while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if files >= 2000 {
                truncated = true;
                break 'scan;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(entry.path());
            } else {
                files += 1;
                bytes += fs::symlink_metadata(entry.path()).map_or(0, |s| s.len());
            }
        }
    }
    json!({"path":relative,"bytes":bytes,"mtime":mtime,"files":files,"truncated":truncated})
}
