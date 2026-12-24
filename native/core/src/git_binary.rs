//! Shared Git executable resolution across core and gateway.
//!
//! On macOS, GUI/launchd processes often inherit a minimal PATH containing only
//! `/usr/bin:/bin:/usr/sbin:/sbin`, where `/usr/bin/git` is a Command Line Tools
//! shim that fails when CLT is not installed. This resolver checks an explicit
//! override (`MULTICC_GIT_BIN`), the MultiCC portable Git (`~/.multicc/git/bin/git`),
//! every executable `git` entry on `PATH` (skipping `/usr/bin/git` when CLT is
//! absent), and standard macOS installation locations.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const XCODE_SELECT: &str = "/usr/bin/xcode-select";
const MACOS_FALLBACK_GITS: &[&str] = &[
    "/opt/homebrew/bin/git",
    "/usr/local/bin/git",
    "/opt/local/bin/git",
    "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
];

pub fn env_home() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

pub fn portable_git_dir(home: &Path) -> PathBuf {
    let dir = std::env::var_os("MULTICC_PORTABLE_GIT_DIR")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".multicc/git"));
    if dir.is_absolute() {
        dir
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| home.to_owned())
            .join(dir)
    }
}

pub fn portable_git(home: &Path) -> PathBuf {
    portable_git_dir(home).join("bin/git")
}

pub fn is_executable(path: &Path) -> bool {
    let Ok(stat) = path.metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        stat.is_file() && stat.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        stat.is_file()
    }
}

pub fn find_all_in_path_env(name: &str, path_env: Option<&OsString>) -> Vec<PathBuf> {
    let Some(path) = path_env else {
        return Vec::new();
    };
    #[cfg(windows)]
    let name = format!("{name}.exe");
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for dir in std::env::split_paths(path) {
        let candidate = dir.join(Path::new(&name));
        let candidate = if candidate.is_absolute() {
            candidate
        } else {
            match std::env::current_dir() {
                Ok(cwd) => cwd.join(candidate),
                Err(_) => continue,
            }
        };
        if is_executable(&candidate) && seen.insert(candidate.clone()) {
            results.push(candidate);
        }
    }
    results
}

pub fn find_all_in_path(name: &str) -> Vec<PathBuf> {
    find_all_in_path_env(name, std::env::var_os("PATH").as_ref())
}

pub fn macos_clt_installed() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    Command::new(XCODE_SELECT)
        .arg("-p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn path_includes_usr_bin(path_env: Option<&OsString>) -> bool {
    match path_env {
        None => true,
        Some(path) => std::env::split_paths(path).any(|dir| dir == Path::new("/usr/bin")),
    }
}

/// Collect all executable Git candidates in priority order:
/// 1. `MULTICC_GIT_BIN` (if set and executable)
/// 2. `~/.multicc/git/bin/git` (macOS portable Git)
/// 3. All executable `git` binaries on `PATH`
/// 4. Standard macOS installation locations (only when `PATH` is unset or includes `/usr/bin`)
pub fn resolve_git_candidates_with(
    home: Option<&Path>,
    path_env: Option<&OsString>,
    explicit_bin: Option<&OsString>,
    is_macos: bool,
) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    let mut push = |path: PathBuf| {
        if is_executable(&path) && seen.insert(path.clone()) {
            candidates.push(path);
        }
    };

    if let Some(bin) = explicit_bin.filter(|v| !v.is_empty()) {
        push(PathBuf::from(bin));
    }
    if is_macos {
        if let Some(home_dir) = home {
            push(portable_git(home_dir));
        }
    }
    for path in find_all_in_path_env("git", path_env) {
        push(path);
    }
    if is_macos && path_includes_usr_bin(path_env) {
        for fallback in MACOS_FALLBACK_GITS {
            push(PathBuf::from(fallback));
        }
    }
    candidates
}

pub fn resolve_git_candidates(home: Option<&Path>) -> Vec<PathBuf> {
    let owned_home = if home.is_none() { env_home() } else { None };
    let resolved_home = home.or(owned_home.as_deref());
    resolve_git_candidates_with(
        resolved_home,
        std::env::var_os("PATH").as_ref(),
        std::env::var_os("MULTICC_GIT_BIN").as_ref(),
        cfg!(target_os = "macos"),
    )
}

pub fn select_git_binary<F>(
    candidates: Vec<PathBuf>,
    is_macos: bool,
    mut clt_ok: F,
) -> Option<PathBuf>
where
    F: FnMut() -> bool,
{
    let mut clt_cached: Option<bool> = None;
    for candidate in candidates {
        if is_macos && candidate == Path::new("/usr/bin/git") {
            let installed = *clt_cached.get_or_insert_with(&mut clt_ok);
            if !installed {
                continue;
            }
        }
        return Some(candidate);
    }
    None
}

pub fn resolve_git_binary(home: Option<&Path>) -> Option<PathBuf> {
    select_git_binary(
        resolve_git_candidates(home),
        cfg!(target_os = "macos"),
        macos_clt_installed,
    )
}

/// Returns the best available Git executable path, falling back to bare `"git"`
/// so callers still surface the standard OS error when no Git is installed.
pub fn git_program() -> PathBuf {
    resolve_git_binary(None).unwrap_or_else(|| PathBuf::from("git"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "multicc-git-bin-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_exec(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, "#!/bin/sh\necho git version 2.40.0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn skips_macos_shim_when_clt_missing_and_picks_later_candidate() {
        let picked = select_git_binary(
            vec![
                PathBuf::from("/usr/bin/git"),
                PathBuf::from("/opt/homebrew/bin/git"),
            ],
            true,
            || false,
        );
        assert_eq!(picked, Some(PathBuf::from("/opt/homebrew/bin/git")));
    }

    #[test]
    fn explicit_bin_and_portable_git_take_priority_over_path() {
        let root = temp_dir("priority");
        let home = root.join("home");
        let path_dir = root.join("bin");
        let explicit = root.join("custom/git");
        let portable = home.join(".multicc/git/bin/git");
        let path_git = path_dir.join(if cfg!(windows) { "git.exe" } else { "git" });
        make_exec(&explicit);
        make_exec(&portable);
        make_exec(&path_git);

        let path_env = std::env::join_paths([&path_dir]).unwrap();
        let explicit_os = explicit.as_os_str().to_os_string();
        let list =
            resolve_git_candidates_with(Some(&home), Some(&path_env), Some(&explicit_os), true);
        assert_eq!(list.first(), Some(&explicit));
        assert_eq!(list.get(1), Some(&portable));
        assert_eq!(list.get(2), Some(&path_git));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn isolated_path_without_usr_bin_does_not_leak_macos_fallbacks() {
        let root = temp_dir("isolated");
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();
        let path_env = std::env::join_paths([&empty]).unwrap();
        let list = resolve_git_candidates_with(Some(&root), Some(&path_env), None, true);
        assert!(list.is_empty(), "expected empty candidates, got {list:?}");
        let _ = fs::remove_dir_all(&root);
    }
}
