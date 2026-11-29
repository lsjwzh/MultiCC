//! Small filesystem jobs used when the caller supplies an actor-bound Git port.
//! File IO stays off the JS thread while every Git command remains observable.
use super::{digest, fs, hex, Path, OPERATION_MARKERS, SHA256};
use serde_json::{json, Value};

// libuv's realpath removes the Windows extended-length prefix. Keep that
// representation for repo IDs and actor-bound Git paths, including UNC roots.
#[cfg(any(windows, test))]
fn windows_realpath_text(path: &str) -> std::borrow::Cow<'_, str> {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}").into();
    }
    if let Some(drive) = path.strip_prefix(r"\\?\") {
        let bytes = drive.as_bytes();
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1..3] == *b":\\" {
            return drive.into();
        }
    }
    path.into()
}

fn canonical_path(path: &Path) -> std::io::Result<std::path::PathBuf> {
    let path = fs::canonicalize(path)?;
    #[cfg(windows)]
    let path = std::path::PathBuf::from(windows_realpath_text(&path.to_string_lossy()).as_ref());
    Ok(path)
}

pub fn observe_path(operation: &str, path: &Path, depth: f64) -> Value {
    let io = |e: std::io::Error| -> Value {
        let code = match e.kind() {
            std::io::ErrorKind::NotFound => "ENOENT",
            std::io::ErrorKind::PermissionDenied => "EACCES",
            std::io::ErrorKind::NotADirectory => "ENOTDIR",
            _ => "EIO",
        };
        json!({"ok":false,"error":{"code":code,"message":e.to_string()}})
    };
    let failure = |code: &str| json!({"ok":false,"error":{"message":code}});
    match operation {
        "realpath" => match canonical_path(path) {
            Ok(path) => {
                let path = path.to_string_lossy();
                json!({"ok":true,"path":path,"repoId":format!("repo_{}",&hex(digest(&SHA256,path.as_bytes()).as_ref())[..32])})
            }
            Err(e) => io(e),
        },
        "markers" => {
            for marker in OPERATION_MARKERS {
                match fs::symlink_metadata(path.join(marker)) {
                    Ok(_) => return failure("code_git_operation"),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return io(e),
                }
            }
            json!({"ok":true})
        }
        "gitlink" => {
            let stat = match fs::symlink_metadata(path) {
                Ok(stat) => stat,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return json!({"ok":true,"state":"absent"})
                }
                Err(e) => return io(e),
            };
            if !stat.is_dir() {
                return failure("code_file_unsupported");
            }
            match canonical_path(path) {
                Ok(real) if real != path => return failure("code_parent_unsupported"),
                Err(e) => return io(e),
                _ => {}
            }
            let entries = match fs::read_dir(path).and_then(|entries| {
                entries
                    .map(|e| e.map(|e| e.file_name()))
                    .collect::<std::io::Result<Vec<_>>>()
            }) {
                Ok(entries) => entries,
                Err(e) => return io(e),
            };
            if entries.is_empty() {
                return json!({"ok":true,"state":"uninitialized"});
            }
            if depth >= 4. || !entries.iter().any(|name| name == ".git") {
                return failure("code_index_unsupported");
            }
            json!({"ok":true,"state":"repository"})
        }
        _ => failure("code_path_unsupported"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn realpath_uses_node_drive_and_unc_spelling() {
        for (input, expected) in [
            (r"\\?\C:\repo\日本語", r"C:\repo\日本語"),
            (r"\\?\z:\", r"z:\"),
            (r"\\?\UNC\server\share\repo", r"\\server\share\repo"),
            (r"C:\repo", r"C:\repo"),
            (r"\\server\share", r"\\server\share"),
            (r"\\?\Volume{abc}\", r"\\?\Volume{abc}\"),
            ("/tmp/repo", "/tmp/repo"),
        ] {
            assert_eq!(windows_realpath_text(input), expected);
        }
    }
    #[test]
    fn actor_path_checks_distinguish_empty_missing_nested_and_active_operations() {
        let root = std::env::temp_dir().join(format!(
            "code-path-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let root = canonical_path(&root).unwrap();
        assert_eq!(
            observe_path("gitlink", &root.join("missing"), 0.)["state"],
            "absent"
        );
        assert_eq!(observe_path("gitlink", &root, 0.)["state"], "uninitialized");
        fs::write(root.join(".git"), "gitdir: elsewhere").unwrap();
        assert_eq!(observe_path("gitlink", &root, 3.)["state"], "repository");
        assert_eq!(
            observe_path("gitlink", &root, 4.)["error"]["message"],
            "code_index_unsupported"
        );
        fs::write(root.join("REBASE_HEAD"), "stale").unwrap();
        assert_eq!(observe_path("markers", &root, 0.)["ok"], true);
        fs::write(root.join("index.lock"), "").unwrap();
        assert_eq!(
            observe_path("markers", &root, 0.)["error"]["message"],
            "code_git_operation"
        );
        let observed = observe_path("realpath", &root, 0.);
        assert_eq!(observed["path"], root.to_string_lossy().as_ref());
        assert!(observed["repoId"].as_str().unwrap().starts_with("repo_"));
        fs::remove_dir_all(root).unwrap();
    }
    #[cfg(unix)]
    #[test]
    fn gitlinks_reject_symlink_roots_and_symlink_parents() {
        let root = std::env::temp_dir().join(format!(
            "code-path-links-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("actual/child")).unwrap();
        std::os::unix::fs::symlink(root.join("actual"), root.join("link")).unwrap();
        assert_eq!(
            observe_path("gitlink", &root.join("link"), 0.)["error"]["message"],
            "code_file_unsupported"
        );
        assert_eq!(
            observe_path("gitlink", &root.join("link/child"), 0.)["error"]["message"],
            "code_parent_unsupported"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
