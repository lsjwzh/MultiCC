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
    let is_diag = tools.iter().any(|t| t.name == "diagnose");
    let suffix = if is_diag {
        format!(
            "Local MultiCC diagnostic agent. cwd: {}\nTools: {}. Verify facts with tools when needed; never invent evidence or expose secrets; keep reply concise.",
            cwd.display(),
            names
        )
    } else {
        format!(
            "Local Aux agent. cwd: {}\nTools: {}. Read before edit; prefer edit over write; keep commands and final reply concise.",
            cwd.display(),
            names
        )
    };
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
    fn coding_and_diagnose_prompts_stay_ultra_compact() {
        for profile in [
            AgentProfile::Coding,
            AgentProfile::Diagnose,
            AgentProfile::DiagnoseFix,
        ] {
            let specs = specs_for_profile(profile);
            let prompt = build_system_prompt(None, Path::new("/Users/dev/project"), &specs);
            let tokens = estimate_tokens(&prompt);
            assert!(
                tokens <= 85,
                "system prompt too large for {:?}: {tokens} tokens ({prompt})",
                profile
            );
        }
    }
}
