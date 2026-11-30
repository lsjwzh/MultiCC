//! File discovery and readiness of Codex TUI mirror sessions.
pub mod files;
use regex::Regex;
use std::sync::LazyLock;
pub fn pane_status(pane: &str, has_rollout: bool) -> &'static str {
    static READY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?-u:\bReady\b)").unwrap());
    let lines = pane.split('\n').collect::<Vec<_>>();
    let visible = lines[lines.len().saturating_sub(45)..].join("\n");
    if has_rollout
        || READY.is_match(&visible)
        || visible.contains("OpenAI Codex")
            && visible.lines().any(|l| {
                l.strip_prefix('›')
                    .is_some_and(|s| s.starts_with(char::is_whitespace))
            })
    {
        "ready"
    } else if visible
        .to_ascii_lowercase()
        .contains("do you trust the contents of this directory?")
    {
        "trust"
    } else {
        "starting"
    }
}
