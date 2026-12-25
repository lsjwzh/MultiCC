//! Ultra-compact system prompt builder.
//!
//! Token budget invariant:
//! - When `tools` is empty (`AgentProfile::None`), returns the caller's exact
//!   `system_prompt` with ZERO added tokens.
//! - When tools are enabled, appends a single compact ~35-token instruction block
//!   so prompt overhead stays far below heavy coding harnesses.
use crate::types::ToolSpec;
use std::path::Path;

pub fn build_system_prompt(caller_prompt: Option<&str>, cwd: &Path, tools: &[ToolSpec]) -> String {
    let base = caller_prompt.map(str::trim).unwrap_or("");
    if tools.is_empty() {
        return base.to_string();
    }
    let names = tools.iter().map(|t| t.name).collect::<Vec<_>>().join(",");
    let suffix = format!(
        "Local Aux agent. cwd: {}\nTools: {}. Read before edit; prefer edit over write; keep commands and final reply concise.",
        cwd.display(),
        names
    );
    if base.is_empty() {
        suffix
    } else {
        format!("{base}\n\n{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::specs_for_profile;
    use crate::types::{estimate_tokens, AgentProfile};

    #[test]
    fn no_tools_adds_zero_tokens() {
        let out = build_system_prompt(Some("Return JSON."), Path::new("/tmp"), &[]);
        assert_eq!(out, "Return JSON.");
        assert_eq!(build_system_prompt(None, Path::new("/tmp"), &[]), "");
    }

    #[test]
    fn coding_prompt_stays_ultra_compact() {
        let specs = specs_for_profile(AgentProfile::Coding);
        let prompt = build_system_prompt(None, Path::new("/Users/dev/project"), &specs);
        let tokens = estimate_tokens(&prompt);
        assert!(
            tokens <= 80,
            "system prompt too large: {tokens} tokens ({prompt})"
        );
    }
}
