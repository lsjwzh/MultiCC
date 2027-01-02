//! Content policy for automatic (per-turn) commits.
//!
//! Only source code, configuration and intentionally versioned build inputs
//! or generated artifacts belong in Git. Temporary output, caches, installed
//! dependencies, logs, local databases, secrets, screenshots and other user
//! data must never be swept into the repository by a blanket `git add -A`.
//!
//! The policy only ever judges *untracked* paths: a tracked file was already
//! deliberately versioned, so its modifications are always committed. An
//! untracked path is also kept whenever the repository already versions the
//! same kind of file in the same place (established asset folders, committed
//! `dist/` bundles, test fixtures, ...), so required artifacts keep flowing.
//!
//! Rejected paths are recorded as anchored patterns in a managed block of the
//! repository's local `info/exclude`, which Git shares between the main
//! checkout and every worktree. From then on `git add -A`, `git status` and
//! the base-dirty merge gate ignore them, while the files stay on disk.

use std::collections::HashSet;

use serde_json::{json, Value};

/// Untracked files larger than this are treated as data, never as source.
pub const LARGE_FILE_BYTES: u64 = 10 * 1024 * 1024;
pub const BLOCK_BEGIN: &str =
    "# >>> multicc auto-commit: temp output / user data kept out of Git (local only) >>>";
pub const BLOCK_END: &str = "# <<< multicc auto-commit <<<";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    /// Untracked path as reported by `git status`.
    pub path: String,
    /// Anchored gitignore pattern recorded in `info/exclude`.
    pub pattern: String,
    pub reason: &'static str,
}

/// Directories that only ever hold temporary output, caches, installed
/// dependencies, build output or runtime user data.
const SCRATCH_DIRS: &[(&str, &str)] = &[
    ("tmp", "temp"),
    ("temp", "temp"),
    (".tmp", "temp"),
    (".temp", "temp"),
    ("scratch", "temp"),
    (".scratch", "temp"),
    (".cache", "cache"),
    ("__pycache__", "cache"),
    (".pytest_cache", "cache"),
    (".mypy_cache", "cache"),
    (".ruff_cache", "cache"),
    (".tox", "cache"),
    (".nox", "cache"),
    (".gradle", "cache"),
    (".dart_tool", "cache"),
    (".parcel-cache", "cache"),
    (".turbo", "cache"),
    (".next", "cache"),
    (".nuxt", "cache"),
    (".svelte-kit", "cache"),
    (".angular", "cache"),
    (".nyc_output", "cache"),
    (".ipynb_checkpoints", "cache"),
    ("coverage", "cache"),
    ("htmlcov", "cache"),
    ("deriveddata", "cache"),
    ("node_modules", "dependencies"),
    ("bower_components", "dependencies"),
    (".pnpm-store", "dependencies"),
    (".venv", "dependencies"),
    ("venv", "dependencies"),
    ("build", "build-output"),
    ("dist", "build-output"),
    ("out", "build-output"),
    ("target", "build-output"),
    ("output", "user-data"),
    ("outputs", "user-data"),
    ("downloads", "user-data"),
    ("uploads", "user-data"),
    ("screenshots", "user-data"),
    ("recordings", "user-data"),
];

/// Directory names that are usually runtime data but are also common names
/// for source modules (`lib/data/`, `src/logs/`): only non-code files inside
/// them are rejected, one file at a time.
const DATA_DIRS: &[(&str, &str)] = &[
    ("data", "user-data"),
    ("log", "log"),
    ("logs", "log"),
    ("cache", "cache"),
];

/// Directory names whose binary/data files are intentional project content.
const ASSET_DIRS: &[&str] = &[
    "assets",
    "asset",
    "static",
    "public",
    "res",
    "resources",
    "images",
    "image",
    "img",
    "icons",
    "icon",
    "fonts",
    "media",
    "docs",
    "doc",
    "documentation",
    "fixtures",
    "fixture",
    "testdata",
    "test-data",
    "test_data",
    "__snapshots__",
    "snapshots",
    "golden",
    "goldens",
    "examples",
    "example",
    "samples",
    "sample",
];

const CODE_EXT: &[&str] = &[
    "rs", "js", "mjs", "cjs", "ts", "tsx", "jsx", "mts", "cts", "py", "go", "java", "kt", "kts",
    "swift", "dart", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "m", "mm", "cs", "rb", "php",
    "scala", "sh", "bash", "zsh", "ps1", "vue", "svelte", "lua", "sql",
];

const SECRET_EXT: &[&str] = &[
    "pem",
    "key",
    "p12",
    "pfx",
    "keystore",
    "jks",
    "mobileprovision",
];

/// File kinds that are temporary output or user data unless the repository
/// already versions that kind of file next to them.
const EXT_RULES: &[(&str, &[&str])] = &[
    ("log", &["log"]),
    (
        "temp",
        &[
            "tmp",
            "temp",
            "bak",
            "orig",
            "rej",
            "pid",
            "pyc",
            "pyo",
            "class",
            "o",
            "obj",
            "tsbuildinfo",
            "heapsnapshot",
            "cpuprofile",
        ],
    ),
    (
        "database",
        &[
            "db",
            "sqlite",
            "sqlite3",
            "db-wal",
            "db-shm",
            "db-journal",
            "sqlite-wal",
            "sqlite-shm",
            "sqlite3-wal",
            "sqlite3-shm",
            "jsonl",
            "ndjson",
            "har",
        ],
    ),
    (
        "media",
        &[
            "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "bmp", "tif", "tiff", "mp4",
            "mov", "m4v", "avi", "mkv", "webm", "mp3", "wav", "m4a", "aac", "flac", "ogg",
        ],
    ),
    (
        "archive-document",
        &[
            "zip", "tar", "gz", "tgz", "bz2", "xz", "7z", "rar", "dmg", "iso", "pkg", "apk", "aab",
            "ipa", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "csv", "numbers", "pages",
        ],
    ),
];

fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

fn lookup(table: &[(&str, &'static str)], name: &str) -> Option<&'static str> {
    table
        .iter()
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, reason)| *reason)
}

fn is_junk(name: &str) -> bool {
    matches!(
        name,
        ".DS_Store" | "Thumbs.db" | "ehthumbs.db" | "desktop.ini" | "nohup.out"
    ) || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with('~')
        || name.starts_with(".#")
}

fn is_secret_name(name: &str) -> bool {
    if name == ".env" {
        return true;
    }
    if let Some(suffix) = name.strip_prefix(".env.") {
        return !matches!(
            suffix.to_ascii_lowercase().as_str(),
            "example" | "sample" | "template" | "dist" | "defaults"
        );
    }
    ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"]
        .iter()
        .any(|key| name.starts_with(key))
        || matches!(name, ".netrc" | ".pgpass" | "credentials.json")
}

/// Where the repository already versions files, derived from `git ls-files`.
#[derive(Debug, Default)]
pub struct Tracked {
    /// Every directory that contains at least one tracked file (any depth).
    dirs: HashSet<String>,
    /// `(parent directory, extension)` of every tracked file.
    direct: HashSet<(String, String)>,
    /// `(ancestor directory, extension)` for every non-root ancestor.
    subtree: HashSet<(String, String)>,
}

impl Tracked {
    pub fn from_ls_files(raw: &str) -> Self {
        Self::from_paths(raw.split('\0').filter(|path| !path.is_empty()))
    }

    pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut tracked = Self::default();
        for path in paths {
            let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
            let Some((name, dirs)) = parts.split_last() else {
                continue;
            };
            let ext = extension(name);
            for i in 0..dirs.len() {
                let prefix = dirs[..=i].join("/");
                if let Some(ext) = &ext {
                    tracked.subtree.insert((prefix.clone(), ext.clone()));
                }
                tracked.dirs.insert(prefix);
            }
            if let Some(ext) = ext {
                tracked.direct.insert((dirs.join("/"), ext));
            }
        }
        tracked
    }

    fn direct_kind(&self, dirs: &[&str], ext: &str) -> bool {
        self.direct.contains(&(dirs.join("/"), ext.to_owned()))
    }

    /// The same extension is already versioned in the parent directory, or
    /// anywhere below the parent / grandparent (never the repository root).
    fn same_kind_nearby(&self, dirs: &[&str], ext: &str) -> bool {
        if self.direct_kind(dirs, ext) {
            return true;
        }
        (dirs.len().saturating_sub(2)..dirs.len()).any(|end| {
            self.subtree
                .contains(&(dirs[..=end].join("/"), ext.to_owned()))
        })
    }
}

/// Escape a repository-relative path for use in a gitignore pattern.
pub fn escape(path: &str) -> String {
    let trimmed = path.trim_end_matches(' ');
    let mut out = String::with_capacity(path.len() + 4);
    for c in trimmed.chars() {
        if matches!(c, '\\' | '*' | '?' | '[') {
            out.push('\\');
        }
        out.push(c);
    }
    for _ in 0..(path.len() - trimmed.len()) {
        out.push_str("\\ ");
    }
    out
}

/// Decide whether an automatic commit may add the untracked `path`.
///
/// Returns `None` to keep (commit) the path, or the pattern that keeps it out
/// of Git. `size` is the on-disk size for regular files.
pub fn classify(path: &str, size: Option<u64>, tracked: &Tracked) -> Option<Skip> {
    if path.is_empty() || path.contains(['\n', '\r']) {
        return None;
    }
    let is_dir = path.ends_with('/');
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|part| *part == "." || *part == "..") {
        return None;
    }
    let (name, dirs): (Option<&str>, &[&str]) = if is_dir {
        (None, &parts[..])
    } else {
        let (name, dirs) = parts.split_last()?;
        (Some(*name), dirs)
    };
    let ext = name.and_then(extension);
    let skip = |pattern: String, reason: &'static str| {
        Some(Skip {
            path: path.to_owned(),
            pattern,
            reason,
        })
    };
    let file_pattern = || format!("/{}", escape(&parts.join("/")));

    if let Some(name) = name {
        if is_junk(name) {
            return skip(file_pattern(), "os-junk");
        }
        if is_secret_name(name) {
            return skip(file_pattern(), "secret");
        }
        if let Some(ext) = ext.as_deref() {
            if SECRET_EXT.contains(&ext) && !tracked.direct_kind(dirs, ext) {
                return skip(file_pattern(), "secret");
            }
        }
    }

    let is_code = ext.as_deref().is_some_and(|ext| CODE_EXT.contains(&ext));
    for (i, dir) in dirs.iter().enumerate() {
        let prefix = dirs[..=i].join("/");
        if tracked.dirs.contains(&prefix) {
            // An established, versioned directory: not scratch space.
            continue;
        }
        let lower = dir.to_ascii_lowercase();
        if let Some(reason) = lookup(SCRATCH_DIRS, &lower) {
            return skip(format!("/{}/", escape(&prefix)), reason);
        }
        if name.is_some() && !is_code {
            if let Some(reason) = lookup(DATA_DIRS, &lower) {
                return skip(file_pattern(), reason);
            }
        }
    }

    name?;
    if size.is_some_and(|size| size > LARGE_FILE_BYTES) {
        return skip(file_pattern(), "large-file");
    }
    let ext = ext?;
    let reason = EXT_RULES
        .iter()
        .find(|(_, exts)| exts.contains(&ext.as_str()))
        .map(|(reason, _)| *reason)?;
    let in_asset_dir = dirs
        .iter()
        .any(|dir| ASSET_DIRS.contains(&dir.to_ascii_lowercase().as_str()));
    if in_asset_dir || tracked.same_kind_nearby(dirs, &ext) {
        return None;
    }
    skip(file_pattern(), reason)
}

/// Merge `patterns` into the managed block of an `info/exclude` file.
///
/// Returns the new file content, or `None` when every pattern is present.
pub fn merge_exclude_block(existing: &str, patterns: &[String]) -> Option<String> {
    let lines: Vec<&str> = existing.lines().collect();
    let begin = lines.iter().position(|line| line.trim_end() == BLOCK_BEGIN);
    let end = begin.and_then(|b| {
        lines[b + 1..]
            .iter()
            .position(|line| line.trim_end() == BLOCK_END)
            .map(|i| b + 1 + i)
    });
    let (before, mut entries, after): (&[&str], Vec<String>, &[&str]) = match (begin, end) {
        (Some(b), Some(e)) => (
            &lines[..b],
            lines[b + 1..e]
                .iter()
                .map(|line| line.trim_end().to_owned())
                .filter(|line| !line.is_empty())
                .collect(),
            &lines[e + 1..],
        ),
        _ => (&lines[..], Vec::new(), &[]),
    };
    let mut changed = false;
    for pattern in patterns {
        if !entries.iter().any(|entry| entry == pattern) {
            entries.push(pattern.clone());
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    let mut out = String::new();
    for line in before {
        out.push_str(line);
        out.push('\n');
    }
    out.push_str(BLOCK_BEGIN);
    out.push('\n');
    for entry in &entries {
        out.push_str(entry);
        out.push('\n');
    }
    out.push_str(BLOCK_END);
    out.push('\n');
    for line in after {
        out.push_str(line);
        out.push('\n');
    }
    Some(out)
}

/// Compact, user-facing summary of the paths kept out of a commit.
pub fn summary(skips: &[Skip]) -> Value {
    let mut patterns: Vec<&str> = Vec::new();
    for skip in skips {
        let pattern = skip.pattern.trim_start_matches('/');
        if !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }
    let shown: Vec<&str> = patterns.iter().take(20).copied().collect();
    json!({
        "count": skips.len(),
        "patterns": shown,
        "more": patterns.len().saturating_sub(shown.len()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn verdict(path: &str, tracked: &Tracked) -> Option<(&'static str, String)> {
        classify(path, Some(10), tracked).map(|skip| (skip.reason, skip.pattern))
    }

    #[test]
    fn keeps_source_and_config_files() {
        let tracked = Tracked::default();
        for path in [
            "src/lib.rs",
            "README.md",
            "package.json",
            "Cargo.lock",
            ".env.example",
            "lib/data/models.dart",
            "src/logs/mod.rs",
            "assets/logo.png",
            "docs/shot.png",
            "tests/fixtures/sample.csv",
        ] {
            assert_eq!(verdict(path, &tracked), None, "{path}");
        }
    }

    #[test]
    fn rejects_temp_output_and_user_data() {
        let tracked = Tracked::default();
        let cases = [
            ("tmp/out.txt", "temp", "/tmp/"),
            ("app/build/x.o", "build-output", "/app/build/"),
            ("node_modules/a/index.js", "dependencies", "/node_modules/"),
            ("debug.log", "log", "/debug.log"),
            (".env", "secret", "/.env"),
            (".env.local", "secret", "/.env.local"),
            ("certs/server.pem", "secret", "/certs/server.pem"),
            ("sub/.DS_Store", "os-junk", "/sub/.DS_Store"),
            ("Screenshot 1.png", "media", "/Screenshot 1.png"),
            ("report.pdf", "archive-document", "/report.pdf"),
            ("data/users.json", "user-data", "/data/users.json"),
            ("state/app.sqlite", "database", "/state/app.sqlite"),
            ("logs/today.txt", "log", "/logs/today.txt"),
        ];
        for (path, reason, pattern) in cases {
            assert_eq!(
                verdict(path, &tracked),
                Some((reason, pattern.to_owned())),
                "{path}"
            );
        }
        let big = classify("model.bin", Some(LARGE_FILE_BYTES + 1), &tracked).unwrap();
        assert_eq!(big.reason, "large-file");
    }

    #[test]
    fn established_locations_keep_required_artifacts() {
        let tracked = Tracked::from_ls_files(
            "dist/app.js\0web/img/a.png\0pg/data/seed.json\0certs/test.pem\0",
        );
        assert_eq!(verdict("dist/app2.js", &tracked), None);
        assert_eq!(verdict("web/img/b.png", &tracked), None);
        assert_eq!(verdict("web/img/new/c.png", &tracked), None);
        assert_eq!(verdict("pg/data/more.json", &tracked), None);
        assert_eq!(verdict("certs/other.pem", &tracked), None);
        // Root-level media is not covered by a png somewhere deep in the tree.
        assert!(verdict("shot.png", &tracked).is_some());
        // Secrets by name are never exempt.
        assert!(verdict("dist/.env", &tracked).is_some());
    }

    #[test]
    fn escapes_glob_characters_and_trailing_spaces() {
        assert_eq!(escape("a[1]*?.log"), "a\\[1]\\*\\?.log");
        assert_eq!(escape("name  "), "name\\ \\ ");
        let tracked = Tracked::default();
        assert_eq!(verdict("bad\nname.log", &tracked), None);
    }

    #[test]
    fn merges_a_single_managed_block() {
        let first = merge_exclude_block("# user\n*.local\n", &["/tmp/".to_owned()]).unwrap();
        assert!(first.starts_with("# user\n*.local\n"));
        assert!(first.contains(&format!("{BLOCK_BEGIN}\n/tmp/\n{BLOCK_END}\n")));
        assert_eq!(merge_exclude_block(&first, &["/tmp/".to_owned()]), None);
        let second = merge_exclude_block(&first, &["/a.log".to_owned()]).unwrap();
        assert_eq!(second.matches(BLOCK_BEGIN).count(), 1);
        assert!(second.contains("/tmp/\n/a.log\n"));
        assert!(merge_exclude_block("", &["/x".to_owned()])
            .unwrap()
            .starts_with(BLOCK_BEGIN));
    }

    #[test]
    fn summary_dedupes_patterns() {
        let skip = |path: &str, pattern: &str| Skip {
            path: path.into(),
            pattern: pattern.into(),
            reason: "temp",
        };
        let value = summary(&[
            skip("tmp/a", "/tmp/"),
            skip("tmp/b", "/tmp/"),
            skip("x.log", "/x.log"),
        ]);
        assert_eq!(value["count"], 3);
        assert_eq!(value["patterns"], json!(["tmp/", "x.log"]));
        assert_eq!(value["more"], 0);
    }
}
