//! Windows Agent Workspace & Microsoft Execution Containers (MXC) awareness (P1-4b).
use crate::policy::DesktopPolicy;
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceInfo {
    pub session_id: u32,
    pub desktop_name: String,
    pub isolated_desktop: bool,
    pub mxc_managed: bool,
    pub principal: String,
}

impl WorkspaceInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "desktopName": self.desktop_name,
            "isolatedDesktop": self.isolated_desktop,
            "mxcManaged": self.mxc_managed,
            "principal": self.principal,
        })
    }
}

fn is_truthy(v: Option<&str>) -> bool {
    matches!(
        v.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on" | "enabled")
    ) || v.is_some_and(|s| {
        !s.trim().is_empty()
            && !matches!(
                s.trim().to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            )
    })
}

pub fn detect_workspace_from_env(
    session_id: u32,
    desktop_name: String,
    env_lookup: impl Fn(&str) -> Option<String>,
) -> WorkspaceInfo {
    let principal = env_lookup("USERNAME")
        .or_else(|| env_lookup("USER"))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "unknown".into());
    let mxc_env = env_lookup("MULTICC_MXC_CONTAINER");
    let workspace_env = env_lookup("WINDOWS_AGENT_WORKSPACE");
    let low_priv_principal = {
        let p = principal.to_ascii_lowercase();
        p.starts_with("wdagutilityaccount")
            || p.starts_with("containeruser")
            || p.starts_with("agentworkspace")
            || p.contains("multicc-agent")
    };
    let mxc_managed =
        is_truthy(mxc_env.as_deref()) || is_truthy(workspace_env.as_deref()) || low_priv_principal;
    let non_default_desktop =
        !desktop_name.is_empty() && !desktop_name.eq_ignore_ascii_case("default");
    let isolated_desktop = non_default_desktop || mxc_managed;
    WorkspaceInfo {
        session_id,
        desktop_name,
        isolated_desktop,
        mxc_managed,
        principal,
    }
}

#[cfg(windows)]
pub fn current_workspace() -> WorkspaceInfo {
    use windows_sys::Win32::System::{
        RemoteDesktop::ProcessIdToSessionId,
        StationsAndDesktops::{GetThreadDesktop, GetUserObjectInformationW, UOI_NAME},
        Threading::{GetCurrentProcessId, GetCurrentThreadId},
    };
    let (session_id, desktop_name) = unsafe {
        let mut sid = 0u32;
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut sid);
        let desk = GetThreadDesktop(GetCurrentThreadId());
        let name = if desk.is_null() {
            String::new()
        } else {
            let mut buf = [0u16; 256];
            let mut needed = 0u32;
            if GetUserObjectInformationW(
                desk,
                UOI_NAME,
                buf.as_mut_ptr().cast(),
                (buf.len() * 2) as u32,
                &mut needed,
            ) != 0
            {
                let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                String::from_utf16_lossy(&buf[..end])
            } else {
                String::new()
            }
        };
        (sid, name)
    };
    detect_workspace_from_env(session_id, desktop_name, |k| std::env::var(k).ok())
}

#[cfg(not(windows))]
pub fn current_workspace() -> WorkspaceInfo {
    detect_workspace_from_env(0, "non-windows".into(), |k| std::env::var(k).ok())
}

/// Generates an MXC-compatible declarative containment policy manifest for
/// Windows Agent Workspaces (tiered child-session & low-privilege boundaries).
pub fn mxc_policy_manifest(policy: &DesktopPolicy) -> Value {
    json!({
        "schemaVersion": "1.0",
        "engine": "microsoft-execution-container",
        "containmentMode": "agent-workspace",
        "component": "multicc-desktop-agent",
        "isolation": {
            "requireDedicatedDesktop": true,
            "childSessionBoundary": true,
            "lowPrivilegePrincipal": true,
            "blockSessionZero": true,
            "pipeAcl": "current-user-only"
        },
        "filesystem": {
            "blockedPaths": [
                "%USERPROFILE%\\.ssh",
                "%USERPROFILE%\\.aws",
                "%USERPROFILE%\\.gnupg",
                "%LOCALAPPDATA%\\Microsoft\\Credentials",
                "%APPDATA%\\Microsoft\\Credentials",
                "%LOCALAPPDATA%\\Google\\Chrome\\User Data\\Default\\Login Data",
                "%LOCALAPPDATA%\\Microsoft\\Edge\\User Data\\Default\\Login Data"
            ],
            "refuseSymlinkVaults": true
        },
        "inputGuards": {
            "yieldOnMouseMove": policy.yield_on_mouse_move,
            "takeoverThresholdPx": crate::MOUSE_TAKEOVER_THRESHOLD_PX,
            "blockProtectedApps": true,
            "blockSecureDesktop": true,
            "physicalEscEmergencyStop": true
        },
        "applications": {
            "allowed": policy.allowed_apps,
            "blocked": policy.blocked_apps
        },
        "blockedOps": policy.blocked_ops
    })
}
