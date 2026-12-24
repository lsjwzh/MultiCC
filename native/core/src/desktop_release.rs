//! Version metadata for the official DeepSeek Harness Desktop feed.

/// Stable Desktop update feeds published by DeepSeek.
pub fn feed_url(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => {
            Some("https://download.deepseek.com/dsh-desk/feeds/mac-arm64/stable-mac.yml")
        }
        ("macos", "x86_64") => {
            Some("https://download.deepseek.com/dsh-desk/feeds/mac-x64/stable-mac.yml")
        }
        ("windows", "x86_64") => {
            Some("https://download.deepseek.com/dsh-desk/feeds/win-x64/stable.yml")
        }
        _ => None,
    }
}

/// The fixed installer URL for the host supported by the Desktop publisher.
pub fn installer_url(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => {
            Some("https://download.deepseek.com/desktop/dsh-latest-macos-arm64.dmg")
        }
        ("macos", "x86_64") => {
            Some("https://download.deepseek.com/desktop/dsh-latest-macos-x64.dmg")
        }
        ("windows", "x86_64") => {
            Some("https://download.deepseek.com/desktop/dsh-latest-windows-x64.exe")
        }
        _ => None,
    }
}

/// Parse the first stable-feed `version:` field.
pub fn latest(feed: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(feed).ok()?;
    text.lines()
        .find_map(|line| line.strip_prefix("version:").map(str::trim))
        .filter(|version| {
            let version = version.strip_prefix('v').unwrap_or(version);
            let mut parts = version.split('-');
            let release = parts.next().unwrap_or_default();
            release.split('.').count() == 3
                && release
                    .split('.')
                    .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        })
        .map(|version| version.strip_prefix('v').unwrap_or(version).to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_supported_desktop_targets() {
        assert!(feed_url("macos", "aarch64").is_some());
        assert!(installer_url("macos", "x86_64").is_some());
        assert!(feed_url("windows", "x86_64").is_some());
        assert!(installer_url("windows", "x86_64").is_some());
        assert!(feed_url("linux", "x86_64").is_none());
    }

    #[test]
    fn parses_feed_version() {
        assert_eq!(
            latest(b"version: 0.3.0-rc.5\nfiles:\n"),
            Some("0.3.0-rc.5".into())
        );
        assert_eq!(latest(b"version: nope\n"), None);
    }
}
