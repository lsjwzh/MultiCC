//! Terminal hook installation and per-process configuration.
#[cfg(unix)]
use crate::{cli_tools_runtime::shell_quote, state_file};
use serde_json::{json, Value};
use std::{io, path::Path};

pub const WORKER_PATH_FILE: &str = "multicc-turn-hook.gateway";
pub const WRAPPER: &str = concat!(
    "#!/bin/sh\n# multicc terminal turn hook\n",
    "[ -n \"$MULTICC_TURN_HOOK_SPOOL\" ] || exit 0\n",
    "dir=$(dirname \"$0\")\n",
    "worker=$(cat \"$dir/multicc-turn-hook.gateway\" 2>/dev/null)\n",
    "if [ -x \"$worker\" ]; then exec \"$worker\" turn-hook 2>/dev/null; fi\n",
    "[ -r \"$dir/multicc-turn-hook.js\" ] || exit 0\n",
    "exec \"${MULTICC_TURN_HOOK_NODE:-node}\" \"$dir/multicc-turn-hook.js\" 2>/dev/null || exit 0\n",
);
pub const CLAUDE: &[(&str, Option<&str>)] = &[
    ("SessionStart", None),
    ("UserPromptSubmit", None),
    ("PreToolUse", Some("AskUserQuestion|ExitPlanMode")),
    ("PostToolUse", None),
    ("Notification", Some("permission_prompt|elicitation_dialog")),
    ("Stop", None),
    ("StopFailure", None),
    ("SessionEnd", None),
];
pub const CODEX: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PermissionRequest",
    "PostToolUse",
    "Stop",
    "Interrupt",
    "SessionEnd",
];

pub fn install(bin: &Path, gateway: &Path) -> io::Result<String> {
    #[cfg(not(unix))]
    {
        let _ = (bin, gateway);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "POSIX terminal hook wrapper required",
        ))
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !bin.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid terminal hook bin directory",
            ));
        }
        let worker = gateway
            .to_str()
            .filter(|path| gateway.is_absolute() && !path.contains(['\r', '\n']))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid terminal hook worker path",
                )
            })?;
        let info = std::fs::metadata(gateway)?;
        if !info.is_file() || info.permissions().mode() & 0o111 == 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "terminal hook worker is not executable",
            ));
        }
        let wrapper = bin.join("multicc-turn-hook");
        let path = wrapper.to_str().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid terminal hook path")
        })?;
        for (file, data, mode) in [
            (
                bin.join(WORKER_PATH_FILE),
                worker.as_bytes(),
                state_file::FILE_MODE,
            ),
            (wrapper.clone(), WRAPPER.as_bytes(), 0o755),
        ] {
            let current = std::fs::symlink_metadata(&file)
                .ok()
                .filter(|meta| meta.is_file() && meta.permissions().mode() & 0o777 == mode)
                .and_then(|_| std::fs::read(&file).ok());
            if current.as_deref() != Some(data) {
                state_file::write_bytes_atomic(&file, data, mode, state_file::DIR_MODE)?;
            }
        }
        // Keep the established command for ordinary paths so existing hook
        // approvals continue to match. Quote paths that require shell syntax.
        Ok(
            if path
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/._-".contains(&byte))
            {
                path.to_owned()
            } else {
                shell_quote(path)
            },
        )
    }
}

pub fn codex_configs(command: &str) -> Vec<String> {
    let cmd = serde_json::to_string(command).expect("hook command string serializes");
    CODEX
        .iter()
        .map(|event| {
            format!("hooks.{event}=[{{hooks=[{{type=\"command\",command={cmd},timeout=10}}]}}]")
        })
        .collect()
}

pub fn claude_settings(
    command: &str,
    base: Option<&Value>,
    ultracode: bool,
) -> Result<Value, String> {
    let mut settings = base
        .filter(|base| !base.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let fields = settings
        .as_object_mut()
        .ok_or("invalid Claude terminal settings")?;
    let hooks = fields
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or("invalid Claude terminal hooks")?;
    for (event, matcher) in CLAUDE {
        let mut group = json!({"hooks":[{"type":"command","command":command,"timeout":10}]});
        if let Some(matcher) = matcher {
            group["matcher"] = json!(matcher);
        }
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or("invalid Claude terminal hook group")?;
        if !groups.contains(&group) {
            groups.push(group);
        }
    }
    if ultracode {
        settings["ultracode"] = json!(true);
    }
    Ok(settings)
}
