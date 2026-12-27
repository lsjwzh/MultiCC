//! Shared Git executable resolution across core and gateway.
//!
//! On macOS, GUI/launchd processes often inherit a minimal PATH containing only
//! `/usr/bin:/bin:/usr/sbin:/sbin`, where `/usr/bin/git` is a Command Line Tools
//! shim that fails when CLT is not installed. On Windows, a running desktop or
//! service process does not inherit PATH updates after Git is installed (or Git
//! may be installed in Git-Bash-only mode). On Linux, user-space installs such
//! as Linuxbrew or `~/.local/bin` may be absent from a GUI/systemd PATH.
//!
//! This resolver checks an explicit override (`MULTICC_GIT_BIN`), the MultiCC
//! portable Git on macOS (`~/.multicc/git/bin/git`), every executable `git`
//! entry on `PATH` (skipping `/usr/bin/git` on macOS when CLT is absent), and
//! standard platform installation locations.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const CACHE_TTL: Duration = Duration::from_secs(60);

#[derive(Clone, PartialEq, Eq)]
struct GitEnvKey {
    explicit_bin: Option<OsString>,
    portable_dir: Option<OsString>,
    home: Option<OsString>,
    path: Option<OsString>,
}

impl GitEnvKey {
    fn current() -> Self {
        Self {
            explicit_bin: std::env::var_os("MULTICC_GIT_BIN"),
            portable_dir: std::env::var_os("MULTICC_PORTABLE_GIT_DIR"),
            home: std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")),
            path: std::env::var_os("PATH"),
        }
    }
}

struct CachedGitProgram {
    key: GitEnvKey,
    path: PathBuf,
    cached_at: Instant,
}

fn git_program_cache() -> &'static Mutex<Option<CachedGitProgram>> {
    static CACHE: OnceLock<Mutex<Option<CachedGitProgram>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn clt_cache() -> &'static Mutex<Option<(Instant, bool)>> {
    static CACHE: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

const XCODE_SELECT: &str = "/usr/bin/xcode-select";
const MACOS_FALLBACK_GITS: &[&str] = &[
    "/opt/homebrew/bin/git",
    "/usr/local/bin/git",
    "/opt/local/bin/git",
    "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
];
const LINUX_FALLBACK_GITS: &[&str] = &["/usr/local/bin/git", "/home/linuxbrew/.linuxbrew/bin/git"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Windows,
    Linux,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }

    fn git_file_name(self) -> &'static str {
        match self {
            Self::Windows => "git.exe",
            _ => "git",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct FallbackRoots {
    pub program_files: Option<PathBuf>,
    pub program_files_x86: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
    pub system_root: Option<PathBuf>,
}

impl FallbackRoots {
    pub fn from_env() -> Self {
        let env_path = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        Self {
            program_files: env_path("ProgramFiles"),
            program_files_x86: env_path("ProgramFiles(x86)"),
            local_app_data: env_path("LOCALAPPDATA"),
            system_root: env_path("SystemRoot")
                .or_else(|| env_path("SYSTEMROOT"))
                .or_else(|| env_path("windir")),
        }
    }
}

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

pub fn find_all_in_path_env_for(
    name: &str,
    path_env: Option<&OsString>,
    platform: Platform,
) -> Vec<PathBuf> {
    let Some(path) = path_env else {
        return Vec::new();
    };
    let file_name = if platform == Platform::Windows && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    let mut seen = HashSet::new();
    let mut results = Vec::new();
    for dir in std::env::split_paths(path) {
        let candidate = dir.join(Path::new(&file_name));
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

pub fn find_all_in_path_env(name: &str, path_env: Option<&OsString>) -> Vec<PathBuf> {
    find_all_in_path_env_for(name, path_env, Platform::current())
}

pub fn find_all_in_path(name: &str) -> Vec<PathBuf> {
    find_all_in_path_env(name, std::env::var_os("PATH").as_ref())
}

pub fn macos_clt_installed() -> bool {
    if !cfg!(target_os = "macos") {
        return true;
    }
    if let Ok(guard) = clt_cache().lock() {
        if let Some((cached_at, installed)) = *guard {
            if cached_at.elapsed() < CACHE_TTL {
                return installed;
            }
        }
    }
    let installed = Command::new(XCODE_SELECT)
        .arg("-p")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if let Ok(mut guard) = clt_cache().lock() {
        *guard = Some((Instant::now(), installed));
    }
    installed
}

fn normalize_win_dir(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn path_allows_fallbacks(
    path_env: Option<&OsString>,
    platform: Platform,
    roots: &FallbackRoots,
) -> bool {
    let Some(path) = path_env else {
        return true;
    };
    match platform {
        Platform::MacOs | Platform::Linux | Platform::Other => {
            std::env::split_paths(path).any(|dir| dir == Path::new("/usr/bin"))
        }
        Platform::Windows => {
            let expected = roots
                .system_root
                .as_deref()
                .map(|root| format!("{}/system32", normalize_win_dir(root)));
            std::env::split_paths(path).any(|dir| {
                let norm = normalize_win_dir(&dir);
                expected.as_deref() == Some(norm.as_str()) || norm.ends_with("/windows/system32")
            })
        }
    }
}

fn platform_fallback_paths(
    platform: Platform,
    home: Option<&Path>,
    roots: &FallbackRoots,
) -> Vec<PathBuf> {
    match platform {
        Platform::MacOs => MACOS_FALLBACK_GITS.iter().map(PathBuf::from).collect(),
        Platform::Linux => {
            let mut list: Vec<PathBuf> = LINUX_FALLBACK_GITS.iter().map(PathBuf::from).collect();
            if let Some(home_dir) = home {
                list.push(home_dir.join(".local/bin/git"));
            }
            list
        }
        Platform::Windows => {
            let mut list = Vec::new();
            if let Some(pf) = roots.program_files.as_deref() {
                list.push(pf.join("Git").join("cmd").join("git.exe"));
                list.push(pf.join("Git").join("bin").join("git.exe"));
            }
            if let Some(pf86) = roots.program_files_x86.as_deref() {
                list.push(pf86.join("Git").join("cmd").join("git.exe"));
                list.push(pf86.join("Git").join("bin").join("git.exe"));
            }
            if let Some(local) = roots.local_app_data.as_deref() {
                list.push(
                    local
                        .join("Programs")
                        .join("Git")
                        .join("cmd")
                        .join("git.exe"),
                );
                list.push(
                    local
                        .join("Programs")
                        .join("Git")
                        .join("bin")
                        .join("git.exe"),
                );
            }
            if let Some(home_dir) = home {
                list.push(home_dir.join("scoop").join("shims").join("git.exe"));
            }
            list
        }
        Platform::Other => Vec::new(),
    }
}

/// Collect all executable Git candidates in priority order:
/// 1. `MULTICC_GIT_BIN` (if set and executable)
/// 2. `~/.multicc/git/bin/git` (macOS portable Git)
/// 3. All executable `git` binaries on `PATH`
/// 4. Standard platform installation locations (only when `PATH` is unset or
///    contains the OS system bin directory so isolated test environments are
///    not polluted)
pub fn resolve_git_candidates_for(
    home: Option<&Path>,
    path_env: Option<&OsString>,
    explicit_bin: Option<&OsString>,
    platform: Platform,
    roots: &FallbackRoots,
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
    if platform == Platform::MacOs {
        if let Some(home_dir) = home {
            push(portable_git(home_dir));
        }
    }
    for path in find_all_in_path_env_for(platform.git_file_name(), path_env, platform) {
        push(path);
    }
    if path_allows_fallbacks(path_env, platform, roots) {
        for fallback in platform_fallback_paths(platform, home, roots) {
            push(fallback);
        }
    }
    candidates
}

pub fn resolve_git_candidates_with(
    home: Option<&Path>,
    path_env: Option<&OsString>,
    explicit_bin: Option<&OsString>,
    is_macos: bool,
) -> Vec<PathBuf> {
    let platform = if is_macos {
        Platform::MacOs
    } else {
        Platform::current()
    };
    resolve_git_candidates_for(
        home,
        path_env,
        explicit_bin,
        platform,
        &FallbackRoots::from_env(),
    )
}

pub fn resolve_git_candidates(home: Option<&Path>) -> Vec<PathBuf> {
    let owned_home = if home.is_none() { env_home() } else { None };
    let resolved_home = home.or(owned_home.as_deref());
    resolve_git_candidates_for(
        resolved_home,
        std::env::var_os("PATH").as_ref(),
        std::env::var_os("MULTICC_GIT_BIN").as_ref(),
        Platform::current(),
        &FallbackRoots::from_env(),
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

// libuv's realpath removes the Windows extended-length prefix. Keep that
// representation for repo IDs and actor-bound Git paths, including UNC roots.
pub(crate) fn strip_windows_verbatim_str(path: &str) -> std::borrow::Cow<'_, str> {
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

#[cfg(any(windows, test))]
pub(crate) fn windows_realpath_text(path: &str) -> std::borrow::Cow<'_, str> {
    strip_windows_verbatim_str(path)
}

/// Git for Windows accepts ordinary drive and UNC names. Keep canonical paths
/// for filesystem operations, converting only Git arguments, environment and cwd.
pub fn strip_windows_verbatim(path: &Path) -> std::borrow::Cow<'_, Path> {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        return match windows_realpath_text(text) {
            std::borrow::Cow::Borrowed(s) => std::borrow::Cow::Borrowed(Path::new(s)),
            std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(PathBuf::from(s)),
        };
    }
    std::borrow::Cow::Borrowed(path)
}

/// Build both synchronous commands and the base for Tokio Git commands.
pub fn command_in(cwd: &Path) -> Command {
    let mut cmd = Command::new(git_program());
    cmd.current_dir(strip_windows_verbatim(cwd));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

/// Returns the best available Git executable path, falling back to bare `"git"`
/// so callers still surface the standard OS error when no Git is installed.
pub fn git_program() -> PathBuf {
    let key = GitEnvKey::current();
    if let Ok(guard) = git_program_cache().lock() {
        if let Some(cached) = guard.as_ref() {
            if cached.key == key
                && cached.cached_at.elapsed() < CACHE_TTL
                && is_executable(&cached.path)
            {
                return cached.path.clone();
            }
        }
    }
    let resolved = resolve_git_binary(None);
    if let Some(ref path) = resolved {
        if let Ok(mut guard) = git_program_cache().lock() {
            *guard = Some(CachedGitProgram {
                key,
                path: path.clone(),
                cached_at: Instant::now(),
            });
        }
        return path.clone();
    }
    PathBuf::from("git")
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

    #[test]
    fn windows_fallbacks_resolve_with_system32_and_stay_isolated_without_it() {
        let root = temp_dir("windows");
        let home = root.join("home");
        let pf = root.join("ProgramFiles");
        let local = root.join("LocalAppData");
        let sys_root = root.join("Windows");
        let sys32 = sys_root.join("System32");
        let empty = root.join("empty");
        fs::create_dir_all(&sys32).unwrap();
        fs::create_dir_all(&empty).unwrap();

        let pf_git = pf.join("Git/cmd/git.exe");
        let local_git = local.join("Programs/Git/cmd/git.exe");
        let scoop_git = home.join("scoop/shims/git.exe");
        make_exec(&pf_git);
        make_exec(&local_git);
        make_exec(&scoop_git);

        let roots = FallbackRoots {
            program_files: Some(pf),
            program_files_x86: None,
            local_app_data: Some(local),
            system_root: Some(sys_root),
        };
        let normal_path = std::env::join_paths([&sys32]).unwrap();
        let list = resolve_git_candidates_for(
            Some(&home),
            Some(&normal_path),
            None,
            Platform::Windows,
            &roots,
        );
        assert_eq!(list, vec![pf_git, local_git, scoop_git]);

        let isolated_path = std::env::join_paths([&empty]).unwrap();
        let isolated = resolve_git_candidates_for(
            Some(&home),
            Some(&isolated_path),
            None,
            Platform::Windows,
            &roots,
        );
        assert!(
            isolated.is_empty(),
            "expected empty candidates, got {isolated:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn linux_fallbacks_resolve_home_local_bin_and_stay_isolated_without_usr_bin() {
        let root = temp_dir("linux");
        let home = root.join("home");
        let empty = root.join("empty");
        fs::create_dir_all(&empty).unwrap();

        let local_git = home.join(".local/bin/git");
        make_exec(&local_git);

        let roots = FallbackRoots::default();
        let normal_path = std::env::join_paths([Path::new("/usr/bin")]).unwrap();
        let list = resolve_git_candidates_for(
            Some(&home),
            Some(&normal_path),
            None,
            Platform::Linux,
            &roots,
        );
        assert!(
            list.contains(&local_git),
            "expected {local_git:?} in {list:?}"
        );

        let isolated_path = std::env::join_paths([&empty]).unwrap();
        let isolated = resolve_git_candidates_for(
            Some(&home),
            Some(&isolated_path),
            None,
            Platform::Linux,
            &roots,
        );
        assert!(
            isolated.is_empty(),
            "expected empty candidates, got {isolated:?}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn git_program_cache_reuses_and_invalidates_on_env_change() {
        let root = temp_dir("cache");
        let first = root.join("git-a");
        let second = root.join("git-b");
        make_exec(&first);
        make_exec(&second);

        let prev = std::env::var_os("MULTICC_GIT_BIN");
        std::env::set_var("MULTICC_GIT_BIN", &first);
        assert_eq!(git_program(), first);
        assert_eq!(git_program(), first);

        std::env::set_var("MULTICC_GIT_BIN", &second);
        assert_eq!(git_program(), second);

        if let Some(val) = prev {
            std::env::set_var("MULTICC_GIT_BIN", val);
        } else {
            std::env::remove_var("MULTICC_GIT_BIN");
        }
        let _ = fs::remove_dir_all(&root);
    }
}
