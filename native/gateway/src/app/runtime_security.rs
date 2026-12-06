//! Boot-time filesystem permission tightening for runtime data directories.
//!
//! Mirrors legacy `src/runtime-security.js` (`secureRuntimeData`):
//! - Ensures `0o700` on `data_root` (only when `data_root != package_root`) and
//!   on existing managed runtime subdirectories (`chat_history`, `events`,
//!   `journal`, `.journal`, `detached`).
//! - Tightens regular files inside `data_root` and those subdirectories
//!   (including `*.json`, `*.sqlite`, `*.sqlite-wal`, `*.sqlite-shm`,
//!   `*.bak1..3`, `*.key`, `*.secret`) to `0o600`.
//! - Never follows symlinks (`symlink_metadata`) and fails open per entry so
//!   transient races or missing files never panic or block gateway startup.

use std::path::Path;

#[cfg(unix)]
const MANAGED_SUBDIRS: &[&str] = &["chat_history", "events", "journal", ".journal", "detached"];

#[cfg(unix)]
const MAX_SUBDIR_DEPTH: usize = 4;

/// Tighten runtime data directory and file permissions on Unix.
/// On non-Unix platforms this is a clean no-op.
#[cfg(unix)]
pub fn secure_runtime_data(data_root: &Path, package_root: &Path) {
    let shared_with_package = same_directory(data_root, package_root);
    if !shared_with_package {
        tighten_dir(data_root);
    }

    tighten_root_files(data_root, shared_with_package);

    for name in MANAGED_SUBDIRS {
        let sub = data_root.join(name);
        tighten_tree(&sub, MAX_SUBDIR_DEPTH);
    }
}

/// Tighten runtime data directory and file permissions on Unix.
/// On non-Unix platforms this is a clean no-op.
#[cfg(not(unix))]
pub fn secure_runtime_data(_data_root: &Path, _package_root: &Path) {}

#[cfg(unix)]
fn same_directory(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(unix)]
fn is_package_metadata_file(name: &str) -> bool {
    matches!(
        name,
        "package.json" | "package-lock.json" | "tsconfig.json" | "jsconfig.json" | "composer.json"
    )
}

#[cfg(unix)]
fn is_runtime_data_file(name: &str) -> bool {
    if is_package_metadata_file(name) {
        return false;
    }
    if name == ".env" {
        return true;
    }
    let lower = name.to_ascii_lowercase();
    [
        ".json",
        ".sqlite",
        ".sqlite-wal",
        ".sqlite-shm",
        ".bak1",
        ".bak2",
        ".bak3",
        ".key",
        ".secret",
    ]
    .iter()
    .any(|suffix| lower.ends_with(suffix))
}

#[cfg(unix)]
fn set_mode_fail_open(path: &Path, target_mode: u32) {
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == ErrorKind::NotFound => return,
        Err(err) => {
            eprintln!(
                "[multicc-gateway/security] stat {} failed: {err}",
                path.display()
            );
            return;
        }
    };
    if meta.file_type().is_symlink() {
        return;
    }
    if (meta.permissions().mode() & 0o777) == target_mode {
        return;
    }
    if let Err(err) = std::fs::set_permissions(path, std::fs::Permissions::from_mode(target_mode)) {
        if err.kind() != ErrorKind::NotFound {
            eprintln!(
                "[multicc-gateway/security] chmod {:o} {} failed: {err}",
                target_mode,
                path.display()
            );
        }
    }
}

#[cfg(unix)]
fn tighten_dir(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    set_mode_fail_open(path, 0o700);
}

#[cfg(unix)]
fn tighten_file(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    set_mode_fail_open(path, 0o600);
}

#[cfg(unix)]
fn tighten_root_files(data_root: &Path, shared_with_package: bool) {
    let Ok(entries) = std::fs::read_dir(data_root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        if shared_with_package {
            let name = entry.file_name();
            if !is_runtime_data_file(&name.to_string_lossy()) {
                continue;
            }
        }
        set_mode_fail_open(&path, 0o600);
    }
}

#[cfg(unix)]
fn tighten_tree(dir: &Path, remaining_depth: usize) {
    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return;
    }
    set_mode_fail_open(dir, 0o700);
    if remaining_depth == 0 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(child_meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if child_meta.file_type().is_symlink() {
            continue;
        }
        if child_meta.is_file() {
            tighten_file(&path);
        } else if child_meta.is_dir() {
            tighten_tree(&path, remaining_depth - 1);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-rt-sec-{}-{tag}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn tightens_isolated_data_root_subdirs_and_runtime_files() {
        let base = temp_dir("isolated");
        let pkg_root = base.join("pkg");
        let data_root = base.join("data");
        fs::create_dir_all(&pkg_root).unwrap();
        fs::create_dir_all(&data_root).unwrap();
        fs::set_permissions(&data_root, Permissions::from_mode(0o755)).unwrap();

        let files = [
            data_root.join("sessions.json"),
            data_root.join("sessions.json.bak1"),
            data_root.join("aux-jobs.sqlite"),
            data_root.join("aux-jobs.sqlite-wal"),
            data_root.join("aux-jobs.sqlite-shm"),
            data_root.join("vault.key"),
            data_root.join("token.secret"),
        ];
        for file in &files {
            fs::write(file, b"sensitive").unwrap();
            fs::set_permissions(file, Permissions::from_mode(0o644)).unwrap();
        }

        let chat_dir = data_root.join("chat_history");
        let events_dir = data_root.join("events");
        let journal_dir = data_root.join("journal");
        let detached_nested = data_root.join("detached").join("job_1");
        for dir in [&chat_dir, &events_dir, &journal_dir, &detached_nested] {
            fs::create_dir_all(dir).unwrap();
            fs::set_permissions(dir, Permissions::from_mode(0o755)).unwrap();
        }
        fs::set_permissions(data_root.join("detached"), Permissions::from_mode(0o755)).unwrap();

        let transcript = chat_dir.join("sess_1.jsonl");
        let detached_log = detached_nested.join("stdout.log");
        for file in [&transcript, &detached_log] {
            fs::write(file, b"data").unwrap();
            fs::set_permissions(file, Permissions::from_mode(0o644)).unwrap();
        }

        // External target behind a symlink must NOT be chmodded.
        let outside = base.join("outside.txt");
        fs::write(&outside, b"public").unwrap();
        fs::set_permissions(&outside, Permissions::from_mode(0o644)).unwrap();
        symlink(&outside, data_root.join("linked.json")).unwrap();

        secure_runtime_data(&data_root, &pkg_root);

        assert_eq!(mode(&data_root), 0o700);
        for file in &files {
            assert_eq!(mode(file), 0o600, "expected 0o600 on {}", file.display());
        }
        assert_eq!(mode(&chat_dir), 0o700);
        assert_eq!(mode(&events_dir), 0o700);
        assert_eq!(mode(&journal_dir), 0o700);
        assert_eq!(mode(&data_root.join("detached")), 0o700);
        assert_eq!(mode(&detached_nested), 0o700);
        assert_eq!(mode(&transcript), 0o600);
        assert_eq!(mode(&detached_log), 0o600);
        assert_eq!(
            mode(&outside),
            0o644,
            "symlink target must remain untouched"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn shared_data_root_does_not_chmod_package_root_or_package_json() {
        let pkg_root = temp_dir("shared");
        fs::set_permissions(&pkg_root, Permissions::from_mode(0o755)).unwrap();

        let pkg_json = pkg_root.join("package.json");
        let sessions = pkg_root.join("sessions.json");
        let sessions_bak = pkg_root.join("sessions.json.bak1");
        let chat_dir = pkg_root.join("chat_history");
        let chat_file = chat_dir.join("s1.jsonl");

        fs::create_dir_all(&chat_dir).unwrap();
        fs::set_permissions(&chat_dir, Permissions::from_mode(0o755)).unwrap();
        for file in [&pkg_json, &sessions, &sessions_bak, &chat_file] {
            fs::write(file, b"{}").unwrap();
            fs::set_permissions(file, Permissions::from_mode(0o644)).unwrap();
        }

        secure_runtime_data(&pkg_root, &pkg_root);

        assert_eq!(
            mode(&pkg_root),
            0o755,
            "package_root itself must not be chmodded when data_root == package_root"
        );
        assert_eq!(
            mode(&pkg_json),
            0o644,
            "package.json must not be chmodded when data_root == package_root"
        );
        assert_eq!(mode(&sessions), 0o600);
        assert_eq!(mode(&sessions_bak), 0o600);
        assert_eq!(mode(&chat_dir), 0o700);
        assert_eq!(mode(&chat_file), 0o600);

        let _ = fs::remove_dir_all(&pkg_root);
    }
}
