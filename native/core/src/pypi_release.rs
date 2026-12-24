//! Upstream version of a CLI that ships as PyPI platform wheels: dsh's
//! `deepseek-harness-runtime-bin` (see `cli_capability::DSH_UPDATE`).
//!
//! Reads the PEP 691 JSON flavour of the simple index and applies the channel
//! rule `dsh_runtime_install.sh` installs by: the highest rc or final release
//! that has a non-yanked wheel for this host. Alpha, beta, dev and post builds
//! are skipped, as the script skips them, so the version check never offers a
//! release the upgrade job would not install.
use serde_json::Value;

/// PEP 691 media type of the JSON simple index.
pub const SIMPLE_JSON: &str = "application/vnd.pypi.simple.v1+json";
const INDEX: &str = "https://pypi.org/simple";

pub fn index_url(project: &str) -> String {
    format!("{INDEX}/{project}/")
}

/// `(prefix, suffix)` of the wheel platform tag this host runs, e.g.
/// `macosx_14_0_arm64`. Mirrors the script's `uname` table.
fn platform(os: &str, arch: &str) -> Option<(&'static str, &'static str)> {
    match (os, arch) {
        ("macos", "aarch64") => Some(("macosx_", "_arm64")),
        ("macos", "x86_64") => Some(("macosx_", "_x86_64")),
        ("linux", "x86_64") => Some(("manylinux_", "_x86_64")),
        ("linux", "aarch64") => Some(("manylinux_", "_aarch64")),
        _ => None,
    }
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn platform_matches(tag: &str, (prefix, suffix): (&str, &str)) -> bool {
    let Some(middle) = tag
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_suffix(suffix))
    else {
        return false;
    };
    matches!(middle.split_once('_'), Some((major, minor)) if digits(major) && digits(minor))
}

/// Ordering key of an rc or final PEP 440 version; `None` for every other
/// spelling (alpha/beta/dev/post/local), which the channel never offers.
fn channel_key(version: &str) -> Option<([u64; 3], u64)> {
    let (release, rc) = match version.find("rc") {
        Some(at) => {
            let number = &version[at + 2..];
            (
                &version[..at],
                digits(number).then(|| number.parse().ok())??,
            )
        }
        None => (version, u64::MAX),
    };
    let mut key = [0u64; 3];
    for (index, part) in release.split('.').enumerate() {
        if !digits(part) {
            return None;
        }
        if let Some(slot) = key.get_mut(index) {
            *slot = part.parse().ok()?;
        }
    }
    Some((key, rc))
}

/// The semver `dsh --version` prints for this key (`0.3.0rc2` -> `0.3.0-rc.2`).
fn semver(([major, minor, patch], rc): ([u64; 3], u64)) -> String {
    if rc == u64::MAX {
        format!("{major}.{minor}.{patch}")
    } else {
        format!("{major}.{minor}.{patch}-rc.{rc}")
    }
}

fn yanked(file: &Value) -> bool {
    // PEP 592: `true` or a reason string both mean yanked.
    match &file["yanked"] {
        Value::Bool(flag) => *flag,
        Value::String(_) => true,
        _ => false,
    }
}

/// Newest installable release of `project` for `os`/`arch` (Rust's
/// `std::env::consts` spelling), as semver; `None` when nothing qualifies.
pub fn latest(index: &Value, project: &str, os: &str, arch: &str) -> Option<String> {
    let host = platform(os, arch)?;
    let dist = project.replace(['-', '.'], "_");
    let mut best = None;
    for file in index.get("files")?.as_array()? {
        let Some(stem) = file["filename"]
            .as_str()
            .and_then(|n| n.strip_suffix(".whl"))
        else {
            continue;
        };
        // `{dist}-{version}-{python}-{abi}-{platform}`; the script reads the same shape.
        let parts: Vec<&str> = stem.split('-').collect();
        let hashed = file["hashes"]["sha256"]
            .as_str()
            .is_some_and(|h| h.len() == 64);
        if yanked(file)
            || !hashed
            || parts.len() != 5
            || parts[0] != dist
            || !platform_matches(parts[4], host)
        {
            continue;
        }
        if let Some(key) = channel_key(parts[1]) {
            if best.is_none_or(|current| key > current) {
                best = Some(key);
            }
        }
    }
    best.map(semver)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PROJECT: &str = "deepseek-harness-runtime-bin";

    fn wheel(version: &str, tag: &str) -> Value {
        json!({
            "filename": format!("deepseek_harness_runtime_bin-{version}-py3-none-{tag}.whl"),
            "hashes": {"sha256": "c".repeat(64)},
            "yanked": false,
        })
    }

    #[test]
    fn picks_the_highest_rc_or_final_wheel_for_the_host() {
        let index = json!({"files": [
            wheel("0.2.2rc2", "macosx_14_0_arm64"),
            wheel("0.3.0rc2", "macosx_14_0_arm64"),
            wheel("0.3.0rc10", "manylinux_2_28_x86_64"),
            wheel("0.4.0a1", "macosx_14_0_arm64"),
            wheel("0.4.0b1", "macosx_14_0_arm64"),
            wheel("0.4.0.dev0", "macosx_14_0_arm64"),
            wheel("0.4.0.post1", "macosx_14_0_arm64"),
            {"filename": "deepseek_harness_runtime_bin-0.3.0rc4.tar.gz", "hashes": {"sha256": "c".repeat(64)}},
        ]});
        assert_eq!(
            latest(&index, PROJECT, "macos", "aarch64").as_deref(),
            Some("0.3.0-rc.2")
        );
        assert_eq!(
            latest(&index, PROJECT, "linux", "x86_64").as_deref(),
            Some("0.3.0-rc.10")
        );
        assert_eq!(latest(&index, PROJECT, "linux", "aarch64"), None);
        assert_eq!(latest(&index, PROJECT, "windows", "x86_64"), None);
    }

    #[test]
    fn a_final_release_outranks_its_candidates_and_yanked_files_never_count() {
        let mut yanked = wheel("0.5.0", "macosx_15_0_arm64");
        yanked["yanked"] = json!("broken upload");
        let mut unhashed = wheel("0.4.1", "macosx_14_0_arm64");
        unhashed["hashes"] = json!({});
        let index = json!({"files": [
            wheel("0.4.0rc3", "macosx_14_0_arm64"),
            wheel("0.4.0", "macosx_14_0_arm64"),
            yanked,
            unhashed,
            wheel("9.0.0", "macosx_14_0_x86_64"),
            {"filename": "other_project-9.9.9-py3-none-macosx_14_0_arm64.whl", "hashes": {"sha256": "c".repeat(64)}},
        ]});
        assert_eq!(
            latest(&index, PROJECT, "macos", "aarch64").as_deref(),
            Some("0.4.0")
        );
        assert_eq!(
            latest(&index, PROJECT, "macos", "x86_64").as_deref(),
            Some("9.0.0")
        );
    }

    #[test]
    fn platform_tags_need_both_glibc_or_macos_numbers() {
        assert!(platform_matches("macosx_14_0_arm64", ("macosx_", "_arm64")));
        assert!(!platform_matches("macosx_14_arm64", ("macosx_", "_arm64")));
        assert!(!platform_matches(
            "macosx_14_0_universal2",
            ("macosx_", "_arm64")
        ));
        assert!(!platform_matches(
            "manylinux_2_28_x86_64.manylinux2014_x86_64",
            ("manylinux_", "_x86_64")
        ));
        assert_eq!(channel_key("0.3.0rc"), None);
        assert_eq!(channel_key("1.2"), Some(([1, 2, 0], u64::MAX)));
        assert_eq!(
            index_url(PROJECT),
            "https://pypi.org/simple/deepseek-harness-runtime-bin/"
        );
    }
}
