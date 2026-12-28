//! Windows filename rules and read-only installer discovery.
use serde::{Deserialize, Serialize};
use std::{
    cmp::Ordering,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// A single Win32 filename component. Device names remain reserved with an
/// extension, including the superscript forms of COM1..3 and LPT1..3.
pub fn valid_filename(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.contains(['<', '>', ':', '"', '/', '\\', '|', '?', '*'])
        || name.chars().any(|c| c < ' ')
        || name.encode_utf16().count() > 255
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !matches!(
        stem.strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT")),
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

/// An installed MSIX / Microsoft Store package root discovered from the Windows
/// AppModel registry without listing the ACL-protected `WindowsApps` folder.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppxPackage {
    pub name: String,
    pub install_location: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryInput {
    pub local_app_data: Option<String>,
    pub app_data: Option<String>,
    #[serde(default)]
    pub git_install_paths: Vec<String>,
    #[serde(default)]
    pub appx_packages: Vec<AppxPackage>,
}

#[derive(Clone, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Discovery {
    pub codex: Option<String>,
    pub path_dirs: Vec<String>,
}

/// Matches the unified ChatGPT / Codex Microsoft Store / MSIX package names
/// (e.g. `OpenAI.Codex_26.530.1101.0_x64__2p2nqsd0c76g0` or
/// `OpenAI.ChatGPT-Desktop_1.2026.x.0_x64__2p2nqsd0c76g0`).
pub fn is_openai_desktop_package(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "openai.codex" | "openai.chatgpt-desktop" | "openai.chatgpt"
    ) || lower.starts_with("openai.codex_")
        || lower.starts_with("openai.chatgpt-desktop_")
        || lower.starts_with("openai.chatgpt_")
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedVersion {
    numeric: Vec<u64>,
    is_stable: bool,
    prerelease: String,
}

impl Ord for ParsedVersion {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numeric
            .cmp(&other.numeric)
            .then_with(|| self.is_stable.cmp(&other.is_stable))
            .then_with(|| self.prerelease.cmp(&other.prerelease))
    }
}

impl PartialOrd for ParsedVersion {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn parse_version_dir(name: &str) -> Option<ParsedVersion> {
    let trimmed = name.trim().trim_start_matches(['v', 'V']);
    if trimmed.is_empty() {
        return None;
    }
    let without_build = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre) = match without_build.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (without_build, None),
    };
    let numeric: Vec<u64> = core
        .split('.')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if numeric.len() < 2 {
        return None;
    }
    Some(ParsedVersion {
        numeric,
        is_stable: pre.is_none(),
        prerelease: pre.unwrap_or_default().to_ascii_lowercase(),
    })
}

fn parse_appx_package_version(name: &str) -> ParsedVersion {
    name.split('_')
        .nth(1)
        .and_then(parse_version_dir)
        .unwrap_or(ParsedVersion {
            numeric: vec![0],
            is_stable: true,
            prerelease: String::new(),
        })
}

fn push_unique_dir(path_dirs: &mut Vec<String>, dir: &Path) {
    let text = dir.to_string_lossy().into_owned();
    if text.is_empty() {
        return;
    }
    if !path_dirs
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&text))
    {
        path_dirs.push(text);
    }
}

fn discover_codex_in_bin_root(root: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(version) = parse_version_dir(&name) else {
                continue;
            };
            let exe = entry.path().join("codex.exe");
            if let Ok(metadata) = exe.metadata() {
                if metadata.is_file() {
                    candidates.push((
                        version,
                        metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        exe,
                    ));
                }
            }
        }
    }
    // Directory enumeration and install timestamps do not define versions.
    candidates.sort();
    if let Some((_, _, exe)) = candidates.pop() {
        return Some(exe);
    }
    let flat = root.join("codex.exe");
    if flat.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Some(flat);
    }
    None
}

/// Bundled Codex CLI paths inside an OpenAI ChatGPT / Codex MSIX package.
/// Deliberately excludes `app\Codex.exe` / `Codex.exe`, which is the Electron
/// desktop GUI executable on case-insensitive Windows filesystems.
const APPX_CODEX_CLI_REL_PATHS: &[&[&str]] = &[
    &["app", "resources", "codex.exe"],
    &["app", "resources", "bin", "codex.exe"],
    &["resources", "codex.exe"],
    &["resources", "bin", "codex.exe"],
];

fn discover_codex_in_appx_packages(packages: &[AppxPackage]) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for pkg in packages {
        if !is_openai_desktop_package(&pkg.name) {
            continue;
        }
        let location = pkg.install_location.trim();
        if location.is_empty() {
            continue;
        }
        let root = PathBuf::from(location);
        let version = parse_appx_package_version(&pkg.name);
        for (priority, rel_parts) in APPX_CODEX_CLI_REL_PATHS.iter().enumerate() {
            let mut exe = root.clone();
            for part in *rel_parts {
                exe.push(part);
            }
            if let Ok(metadata) = exe.metadata() {
                if metadata.is_file() {
                    candidates.push((
                        version,
                        std::cmp::Reverse(priority),
                        metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                        exe,
                    ));
                    break;
                }
            }
        }
    }
    candidates.sort();
    candidates.pop().map(|(_, _, _, exe)| exe)
}

fn discover_codex_in_npm(app_data: &Path) -> Option<PathBuf> {
    let npm_dir = app_data.join("npm");
    for name in ["codex.exe", "codex.cmd", "codex.bat"] {
        let candidate = npm_dir.join(name);
        if candidate
            .metadata()
            .is_ok_and(|metadata| metadata.is_file())
        {
            return Some(candidate);
        }
    }
    None
}

pub fn discover_tools(input: &DiscoveryInput) -> Discovery {
    let mut result = Discovery::default();
    for root in &input.git_install_paths {
        for suffix in ["cmd", "bin"] {
            let dir = PathBuf::from(root).join(suffix);
            if dir.join("git.exe").is_file() {
                push_unique_dir(&mut result.path_dirs, &dir);
                break;
            }
        }
    }
    let mut codex = None;
    if let Some(local) = input.local_app_data.as_deref().filter(|s| !s.is_empty()) {
        let local_path = PathBuf::from(local);
        let staged_root = local_path.join("OpenAI").join("Codex").join("bin");
        let programs_root = local_path
            .join("Programs")
            .join("OpenAI")
            .join("Codex")
            .join("bin");
        codex = discover_codex_in_bin_root(&staged_root)
            .or_else(|| discover_codex_in_bin_root(&programs_root));
    }
    if codex.is_none() {
        codex = discover_codex_in_appx_packages(&input.appx_packages);
    }
    if let Some(app_data) = input.app_data.as_deref().filter(|s| !s.is_empty()) {
        let app_data_path = PathBuf::from(app_data);
        let npm_dir = app_data_path.join("npm");
        if npm_dir.is_dir() {
            push_unique_dir(&mut result.path_dirs, &npm_dir);
        }
        if codex.is_none() {
            codex = discover_codex_in_npm(&app_data_path);
        }
    }
    if let Some(exe) = codex {
        if let Some(parent) = exe.parent() {
            push_unique_dir(&mut result.path_dirs, parent);
        }
        result.codex = Some(exe.to_string_lossy().into_owned());
    }
    result
}

pub fn scan(input: &str) -> Result<String, String> {
    let input: DiscoveryInput = crate::json_lenient::from_str(input)
        .map_err(|_| "invalid_windows_tools_input".to_string())?;
    serde_json::to_string(&discover_tools(&input))
        .map_err(|_| "windows_tools_encode_failed".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn windows_filename_rules_cover_devices_streams_and_trailing_dots() {
        for invalid in [
            "",
            ".",
            "..",
            "con",
            "NuL.txt",
            "PRN .md",
            "aux.tar.gz",
            "COM9",
            "lpt¹.txt",
            "COM²",
            "LPT³",
            "CoNout$",
            "note.md:stream",
            "a|b",
            "a?b",
            "a*b",
            "a<b",
            "a>b",
            "a\"b",
            "a/b",
            "a\\b",
            "a\u{1f}b",
            "a.",
            "a ",
        ] {
            assert!(!valid_filename(invalid), "{invalid:?}");
        }
        for valid in [
            "COM10",
            "console.md",
            ".gitignore",
            "中文 记录.md",
            "file.1",
        ] {
            assert!(valid_filename(valid), "{valid}");
        }
        assert!(!valid_filename(&"a".repeat(256)));
    }

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "multicc-tools-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }
        fn codex(&self, version: &str) -> PathBuf {
            // Join segment by segment: discovery walks OpenAI/Codex/bin per
            // segment, and the String comparison is separator-sensitive.
            let exe = self
                .0
                .join("OpenAI")
                .join("Codex")
                .join("bin")
                .join(version)
                .join("codex.exe");
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, b"fixture").unwrap();
            exe
        }
        fn scan(&self) -> Discovery {
            discover_tools(&DiscoveryInput {
                local_app_data: Some(self.0.to_string_lossy().into_owned()),
                ..DiscoveryInput::default()
            })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn discovers_install_upgrade_and_removal_without_a_path_change() {
        let fixture = Fixture::new();
        assert!(fixture.scan().codex.is_none());
        let old = fixture.codex("0.9.0");
        assert_eq!(
            fixture.scan().codex,
            Some(old.to_string_lossy().into_owned())
        );
        let new = fixture.codex("0.166.0");
        // A later write of an old version must not win over a newer version.
        fixture.codex("0.10.0");
        assert_eq!(
            fixture.scan().codex,
            Some(new.to_string_lossy().into_owned())
        );
        fs::remove_file(new).unwrap();
        assert!(fixture.scan().codex.unwrap().contains("0.10.0"));
    }

    #[test]
    fn supports_prerelease_versions_and_programs_flat_install() {
        let fixture = Fixture::new();
        let beta = fixture.codex("0.166.0-beta.1");
        assert_eq!(
            fixture.scan().codex,
            Some(beta.to_string_lossy().into_owned())
        );
        let stable = fixture.codex("0.166.0");
        assert_eq!(
            fixture.scan().codex,
            Some(stable.to_string_lossy().into_owned())
        );

        let programs_fixture = Fixture::new();
        let flat = programs_fixture
            .0
            .join("Programs")
            .join("OpenAI")
            .join("Codex")
            .join("bin")
            .join("codex.exe");
        fs::create_dir_all(flat.parent().unwrap()).unwrap();
        fs::write(&flat, b"fixture").unwrap();
        assert_eq!(
            programs_fixture.scan().codex,
            Some(flat.to_string_lossy().into_owned())
        );
    }

    #[test]
    fn discovers_unified_chatgpt_codex_msix_cli_and_ignores_gui_binary() {
        let fixture = Fixture::new();
        let old_pkg = fixture.0.join("OpenAI.Codex_26.100.1.0_x64__2p2nqsd0c76g0");
        let new_pkg = fixture
            .0
            .join("OpenAI.ChatGPT-Desktop_26.530.1101.0_x64__2p2nqsd0c76g0");
        let gui_only_pkg = fixture.0.join("OpenAI.Codex_99.0.0.0_x64__2p2nqsd0c76g0");

        let old_cli = old_pkg.join("app").join("resources").join("codex.exe");
        let new_cli = new_pkg.join("app").join("resources").join("codex.exe");
        let gui_exe = gui_only_pkg.join("app").join("Codex.exe");
        for path in [&old_cli, &new_cli, &gui_exe] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"fixture").unwrap();
        }

        let found = discover_tools(&DiscoveryInput {
            local_app_data: Some(fixture.0.join("empty-local").to_string_lossy().into_owned()),
            appx_packages: vec![
                AppxPackage {
                    name: "Other.Vendor_99.0.0.0_x64__abc".into(),
                    install_location: new_pkg.to_string_lossy().into_owned(),
                },
                AppxPackage {
                    name: "OpenAI.Codex_26.100.1.0_x64__2p2nqsd0c76g0".into(),
                    install_location: old_pkg.to_string_lossy().into_owned(),
                },
                AppxPackage {
                    name: "OpenAI.ChatGPT-Desktop_26.530.1101.0_x64__2p2nqsd0c76g0".into(),
                    install_location: new_pkg.to_string_lossy().into_owned(),
                },
                // Higher version package that only has the Electron GUI `app/Codex.exe`
                // must NOT be picked over the real CLI under `app/resources/codex.exe`.
                AppxPackage {
                    name: "OpenAI.Codex_99.0.0.0_x64__2p2nqsd0c76g0".into(),
                    install_location: gui_only_pkg.to_string_lossy().into_owned(),
                },
            ],
            ..DiscoveryInput::default()
        });
        assert_eq!(found.codex, Some(new_cli.to_string_lossy().into_owned()));
        assert_eq!(
            found.path_dirs,
            vec![new_cli.parent().unwrap().to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn falls_back_to_roaming_npm_when_no_desktop_bundle_exists() {
        let fixture = Fixture::new();
        let npm_dir = fixture.0.join("npm");
        fs::create_dir_all(&npm_dir).unwrap();
        let shim = npm_dir.join("codex.cmd");
        fs::write(&shim, b"@echo off\r\n").unwrap();

        let found = discover_tools(&DiscoveryInput {
            app_data: Some(fixture.0.to_string_lossy().into_owned()),
            ..DiscoveryInput::default()
        });
        assert_eq!(found.codex, Some(shim.to_string_lossy().into_owned()));
        assert_eq!(
            found.path_dirs,
            vec![npm_dir.to_string_lossy().into_owned()]
        );
    }

    #[test]
    fn ignores_incomplete_installs_and_non_version_directories() {
        let fixture = Fixture::new();
        fixture.codex("staging");
        fs::create_dir_all(fixture.0.join("OpenAI/Codex/bin/99.0/codex.exe")).unwrap();
        assert!(fixture.scan().codex.is_none());
    }

    #[test]
    fn discovers_git_from_custom_registry_install_paths() {
        let fixture = Fixture::new();
        let root = fixture.0.join("Custom Git");
        fs::create_dir_all(root.join("cmd")).unwrap();
        fs::write(root.join("cmd/git.exe"), b"fixture").unwrap();
        let found = discover_tools(&DiscoveryInput {
            git_install_paths: vec![root.to_string_lossy().into_owned()],
            ..DiscoveryInput::default()
        });
        assert_eq!(found.path_dirs, vec![root.join("cmd").to_string_lossy()]);
    }

    #[test]
    fn empty_or_missing_installs_are_safe() {
        assert_eq!(scan("{}").unwrap(), r#"{"codex":null,"pathDirs":[]}"#);
        assert!(scan("invalid").is_err());
    }
}
