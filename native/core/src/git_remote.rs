//! Multi-host Git remote URL parsing, provider detection, and structured push/sync error
//! classification.
//!
//! Works uniformly for GitHub, GitLab (cloud and self-hosted), Gitee, Bitbucket,
//! Aliyun Codeup, CNB, CODING, GitCode, Azure DevOps, and arbitrary custom/self-hosted
//! HTTP(S) or SSH Git servers.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use url::Url;

/// Structured error codes returned by MultiCC directory push / sync endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GitErrorKind {
    GitAuthRequired,
    GitPermissionDenied,
    GitRemoteAhead,
    GitRepoNotFound,
    GitNetworkError,
    GitSyncConflict,
    GitUnknown,
}

impl GitErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::GitAuthRequired => "git_auth_required",
            Self::GitPermissionDenied => "git_permission_denied",
            Self::GitRemoteAhead => "git_remote_ahead",
            Self::GitRepoNotFound => "git_repo_not_found",
            Self::GitNetworkError => "git_network_error",
            Self::GitSyncConflict => "git_sync_conflict",
            Self::GitUnknown => "git_unknown",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderMeta {
    pub id: String,
    pub label: String,
    pub token_url: Option<String>,
    pub default_username: Option<String>,
    pub requires_username: bool,
    pub supports_repo_create: bool,
    pub supports_device_flow: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteInfo {
    pub name: String,
    pub url: String,
    pub protocol: String,
    pub scheme: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub origin_key: Option<String>,
    pub owner: Option<String>,
    pub repo: Option<String>,
    pub provider: String,
    pub provider_label: String,
    pub token_url: Option<String>,
    pub default_username: Option<String>,
    pub requires_username: bool,
    pub supports_repo_create: bool,
    pub supports_device_flow: bool,
    pub https_equivalent_url: Option<String>,
    pub url_username: Option<String>,
}

/// Detect known Git hosting providers from a host name, falling back cleanly to `custom`
/// for self-hosted Gitea / Forgejo / internal Git servers / LAN IPs.
pub fn detect_provider(host: &str, scheme: &str, port: Option<u16>) -> ProviderMeta {
    let lower = host.trim().to_ascii_lowercase();
    let origin = format_origin(scheme, &lower, port);
    if lower == "github.com" {
        return ProviderMeta {
            id: "github".into(),
            label: "GitHub".into(),
            token_url: Some(
                "https://github.com/settings/tokens/new?scopes=repo&description=MultiCC".into(),
            ),
            default_username: Some("x-access-token".into()),
            requires_username: false,
            supports_repo_create: true,
            supports_device_flow: true,
        };
    }
    if lower == "gitlab.com" || lower.contains("gitlab") {
        return ProviderMeta {
            id: "gitlab".into(),
            label: if lower == "gitlab.com" {
                "GitLab".into()
            } else {
                format!("GitLab ({lower})")
            },
            token_url: Some(format!("{origin}/-/user_settings/personal_access_tokens")),
            default_username: Some("oauth2".into()),
            requires_username: false,
            supports_repo_create: true,
            supports_device_flow: false,
        };
    }
    if lower == "gitee.com" {
        return ProviderMeta {
            id: "gitee".into(),
            label: "Gitee".into(),
            token_url: Some("https://gitee.com/profile/personal_access_tokens/new".into()),
            default_username: None,
            requires_username: true,
            supports_repo_create: true,
            supports_device_flow: false,
        };
    }
    if lower == "bitbucket.org" {
        return ProviderMeta {
            id: "bitbucket".into(),
            label: "Bitbucket".into(),
            token_url: Some("https://bitbucket.org/account/settings/app-passwords/new".into()),
            default_username: None,
            requires_username: true,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    if lower == "codeup.aliyun.com" {
        return ProviderMeta {
            id: "codeup".into(),
            label: "Codeup".into(),
            token_url: Some("https://codeup.aliyun.com/setting/personalAccessToken".into()),
            default_username: None,
            requires_username: true,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    if lower == "cnb.cool" {
        return ProviderMeta {
            id: "cnb".into(),
            label: "CNB".into(),
            token_url: Some("https://cnb.cool/profile/token".into()),
            default_username: Some("cnb".into()),
            requires_username: false,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    if lower == "gitcode.com" || lower == "gitcode.net" {
        return ProviderMeta {
            id: "gitcode".into(),
            label: "GitCode".into(),
            token_url: Some(format!("{origin}/setting/token-classic")),
            default_username: None,
            requires_username: true,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    if lower.ends_with(".coding.net") || lower == "coding.net" {
        return ProviderMeta {
            id: "coding".into(),
            label: "CODING".into(),
            token_url: None,
            default_username: None,
            requires_username: true,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    if lower == "dev.azure.com" || lower.ends_with(".visualstudio.com") {
        return ProviderMeta {
            id: "azure_devops".into(),
            label: "Azure DevOps".into(),
            token_url: None,
            default_username: Some("azure".into()),
            requires_username: false,
            supports_repo_create: false,
            supports_device_flow: false,
        };
    }
    ProviderMeta {
        id: "custom".into(),
        label: if lower.is_empty() {
            "Git".into()
        } else {
            lower
        },
        token_url: None,
        default_username: None,
        requires_username: true,
        supports_repo_create: false,
        supports_device_flow: false,
    }
}

/// Built-in provider presets exposed to Web & App settings UI so users can easily add
/// credentials for popular platforms or any custom self-hosted Git server.
pub fn provider_presets() -> Vec<Value> {
    vec![
        json!({
            "id": "github",
            "label": "GitHub",
            "originKey": "https://github.com",
            "host": "github.com",
            "defaultUsername": "x-access-token",
            "requiresUsername": false,
            "tokenUrl": "https://github.com/settings/tokens/new?scopes=repo&description=MultiCC",
            "supportsRepoCreate": true,
            "supportsDeviceFlow": true,
        }),
        json!({
            "id": "gitlab",
            "label": "GitLab",
            "originKey": "https://gitlab.com",
            "host": "gitlab.com",
            "defaultUsername": "oauth2",
            "requiresUsername": false,
            "tokenUrl": "https://gitlab.com/-/user_settings/personal_access_tokens",
            "supportsRepoCreate": true,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "gitee",
            "label": "Gitee",
            "originKey": "https://gitee.com",
            "host": "gitee.com",
            "defaultUsername": null,
            "requiresUsername": true,
            "tokenUrl": "https://gitee.com/profile/personal_access_tokens/new",
            "supportsRepoCreate": true,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "bitbucket",
            "label": "Bitbucket",
            "originKey": "https://bitbucket.org",
            "host": "bitbucket.org",
            "defaultUsername": null,
            "requiresUsername": true,
            "tokenUrl": "https://bitbucket.org/account/settings/app-passwords/new",
            "supportsRepoCreate": false,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "codeup",
            "label": "Codeup",
            "originKey": "https://codeup.aliyun.com",
            "host": "codeup.aliyun.com",
            "defaultUsername": null,
            "requiresUsername": true,
            "tokenUrl": "https://codeup.aliyun.com/setting/personalAccessToken",
            "supportsRepoCreate": false,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "cnb",
            "label": "CNB",
            "originKey": "https://cnb.cool",
            "host": "cnb.cool",
            "defaultUsername": "cnb",
            "requiresUsername": false,
            "tokenUrl": "https://cnb.cool/profile/token",
            "supportsRepoCreate": false,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "gitcode",
            "label": "GitCode",
            "originKey": "https://gitcode.com",
            "host": "gitcode.com",
            "defaultUsername": null,
            "requiresUsername": true,
            "tokenUrl": "https://gitcode.com/setting/token-classic",
            "supportsRepoCreate": false,
            "supportsDeviceFlow": false,
        }),
        json!({
            "id": "custom",
            "label": "Custom / Self-hosted",
            "originKey": "",
            "host": "",
            "defaultUsername": null,
            "requiresUsername": true,
            "tokenUrl": null,
            "supportsRepoCreate": false,
            "supportsDeviceFlow": false,
        }),
    ]
}

fn format_origin(scheme: &str, host: &str, port: Option<u16>) -> String {
    let scheme = scheme.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "https" => Some(443),
        "http" => Some(80),
        "ssh" => Some(22),
        _ => None,
    };
    match port {
        Some(p) if Some(p) != default_port => format!("{scheme}://{host}:{p}"),
        _ => format!("{scheme}://{host}"),
    }
}

fn extract_owner_repo(path: &str) -> (Option<String>, Option<String>) {
    let trimmed = path.trim_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    if segments.len() >= 2 {
        let repo = segments[segments.len() - 1].to_owned();
        let owner = segments[..segments.len() - 1].join("/");
        (Some(owner), Some(repo))
    } else if segments.len() == 1 {
        (None, Some(segments[0].to_owned()))
    } else {
        (None, None)
    }
}

/// Remove any embedded password/token from a Git remote URL before displaying or logging.
pub fn redact_remote_url(raw_url: &str) -> String {
    let trimmed = raw_url.trim();
    if let Ok(mut parsed) = Url::parse(trimmed) {
        if parsed.password().is_some() {
            let _ = parsed.set_password(None);
        }
        return parsed.to_string();
    }
    trimmed.to_owned()
}

/// Parse an SCP-style SSH Git URL such as `git@github.com:owner/repo.git`.
fn parse_scp_ssh(raw: &str) -> Option<(Option<String>, String, String)> {
    if raw.contains("://")
        || raw.starts_with('/')
        || raw.starts_with("./")
        || raw.starts_with("../")
    {
        return None;
    }
    // Windows drive letters like C:\repo or C:/repo are local paths, not SCP syntax.
    let bytes = raw.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return None;
    }
    let colon = raw.find(':')?;
    let host_part = &raw[..colon];
    let path_part = &raw[colon + 1..];
    if host_part.is_empty() || path_part.is_empty() || host_part.contains('/') {
        return None;
    }
    let (user, host) = match host_part.rsplit_once('@') {
        Some((u, h)) if !h.is_empty() => (Some(u.to_owned()), h.to_ascii_lowercase()),
        Some(_) => return None,
        None => (None, host_part.to_ascii_lowercase()),
    };
    if !host.contains('.') && host != "localhost" {
        return None;
    }
    Some((user, host, path_part.to_owned()))
}

/// Parse any Git remote URL into normalized multi-host `RemoteInfo`.
pub fn parse_remote_url(name: &str, raw_url: &str) -> RemoteInfo {
    let trimmed = raw_url.trim();
    let safe_url = redact_remote_url(trimmed);

    if let Ok(parsed) = Url::parse(trimmed) {
        let scheme = parsed.scheme().to_ascii_lowercase();
        if matches!(scheme.as_str(), "https" | "http") {
            let host = parsed.host_str().map(|h| h.to_ascii_lowercase());
            let port = parsed.port();
            let origin_key = host.as_deref().map(|h| format_origin(&scheme, h, port));
            let (owner, repo) = extract_owner_repo(parsed.path());
            let provider = host
                .as_deref()
                .map(|h| detect_provider(h, &scheme, port))
                .unwrap_or_else(|| detect_provider("", &scheme, port));
            let url_username =
                (!parsed.username().is_empty()).then(|| parsed.username().to_owned());
            return RemoteInfo {
                name: name.to_owned(),
                url: safe_url,
                protocol: scheme.clone(),
                scheme: Some(scheme),
                host,
                port,
                origin_key,
                owner,
                repo,
                provider: provider.id,
                provider_label: provider.label,
                token_url: provider.token_url,
                default_username: provider.default_username,
                requires_username: provider.requires_username,
                supports_repo_create: provider.supports_repo_create,
                supports_device_flow: provider.supports_device_flow,
                https_equivalent_url: None,
                url_username,
            };
        }
        if scheme == "ssh" {
            let host = parsed.host_str().map(|h| h.to_ascii_lowercase());
            let port = parsed.port();
            let path = parsed.path().trim_start_matches('/');
            let (owner, repo) = extract_owner_repo(path);
            let origin_key = host.as_deref().map(|h| format_origin("https", h, None));
            let https_equivalent_url = host
                .as_deref()
                .filter(|_| !path.is_empty())
                .map(|h| format!("https://{h}/{path}"));
            let provider = host
                .as_deref()
                .map(|h| detect_provider(h, "https", None))
                .unwrap_or_else(|| detect_provider("", "https", None));
            let url_username =
                (!parsed.username().is_empty()).then(|| parsed.username().to_owned());
            return RemoteInfo {
                name: name.to_owned(),
                url: safe_url,
                protocol: "ssh".into(),
                scheme: Some("ssh".into()),
                host,
                port,
                origin_key,
                owner,
                repo,
                provider: provider.id,
                provider_label: provider.label,
                token_url: provider.token_url,
                default_username: provider.default_username,
                requires_username: provider.requires_username,
                supports_repo_create: provider.supports_repo_create,
                supports_device_flow: provider.supports_device_flow,
                https_equivalent_url,
                url_username,
            };
        }
        if scheme == "file" {
            return RemoteInfo {
                name: name.to_owned(),
                url: safe_url,
                protocol: "local".into(),
                scheme: Some("file".into()),
                host: None,
                port: None,
                origin_key: None,
                owner: None,
                repo: None,
                provider: "local".into(),
                provider_label: "Local".into(),
                token_url: None,
                default_username: None,
                requires_username: false,
                supports_repo_create: false,
                supports_device_flow: false,
                https_equivalent_url: None,
                url_username: None,
            };
        }
    }

    if let Some((user, host, path)) = parse_scp_ssh(trimmed) {
        let clean_path = path.trim_start_matches('/');
        let (owner, repo) = extract_owner_repo(clean_path);
        let origin_key = Some(format_origin("https", &host, None));
        let https_equivalent_url =
            (!clean_path.is_empty()).then(|| format!("https://{host}/{clean_path}"));
        let provider = detect_provider(&host, "https", None);
        return RemoteInfo {
            name: name.to_owned(),
            url: safe_url,
            protocol: "ssh".into(),
            scheme: Some("ssh".into()),
            host: Some(host),
            port: None,
            origin_key,
            owner,
            repo,
            provider: provider.id,
            provider_label: provider.label,
            token_url: provider.token_url,
            default_username: provider.default_username,
            requires_username: provider.requires_username,
            supports_repo_create: provider.supports_repo_create,
            supports_device_flow: provider.supports_device_flow,
            https_equivalent_url,
            url_username: user,
        };
    }

    RemoteInfo {
        name: name.to_owned(),
        url: safe_url,
        protocol: "local".into(),
        scheme: None,
        host: None,
        port: None,
        origin_key: None,
        owner: None,
        repo: None,
        provider: "local".into(),
        provider_label: "Local".into(),
        token_url: None,
        default_username: None,
        requires_username: false,
        supports_repo_create: false,
        supports_device_flow: false,
        https_equivalent_url: None,
        url_username: None,
    }
}

/// Normalize a user-provided origin, remote URL, or bare hostname into a canonical HTTP(S)
/// credential `origin_key` plus parsed `(scheme, host, port)`.
pub fn normalize_http_origin(input: &str) -> Result<(String, String, String, Option<u16>), String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("请输入 Git 服务器地址或仓库 URL".into());
    }
    if let Some((_, host, _)) = parse_scp_ssh(trimmed) {
        let key = format_origin("https", &host, None);
        return Ok((key, "https".into(), host, None));
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&candidate).map_err(|_| "无效的 Git 服务器地址".to_owned())?;
    let raw_scheme = parsed.scheme().to_ascii_lowercase();
    let scheme = match raw_scheme.as_str() {
        "https" | "http" => raw_scheme.clone(),
        "ssh" => "https".into(),
        _ => return Err("仅支持 http:// 或 https:// 协议的凭据".into()),
    };
    let host = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "缺少有效的服务器主机名".to_owned())?;
    let port = if raw_scheme == "ssh" {
        None
    } else {
        parsed.port()
    };
    let key = format_origin(&scheme, &host, port);
    Ok((key, scheme, host, port))
}

/// Validate a Git remote URL supplied by the user when binding a directory remote.
pub fn validate_remote_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入远程仓库地址".into());
    }
    if trimmed.starts_with('-') {
        return Err("远程仓库地址不能以 '-' 开头".into());
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("远程仓库地址不能包含空格或控制字符".into());
    }
    let info = parse_remote_url("origin", trimmed);
    if matches!(info.protocol.as_str(), "https" | "http" | "ssh") && info.host.is_some() {
        return Ok(trimmed.to_owned());
    }
    Err("请输入有效的 Git 远程仓库地址（如 https://... 或 git@...）".into())
}

/// Classify raw `git push` / `git fetch` / `git pull` stderr into a machine-readable error kind.
pub fn classify_git_error(stderr: &str, protocol: Option<&str>) -> GitErrorKind {
    let lower = stderr.to_ascii_lowercase();
    let is_ssh = protocol == Some("ssh");

    // 1. Merge / rebase conflict markers
    if lower.contains("conflict (")
        || lower.contains("automatic merge failed")
        || lower.contains("could not apply ")
        || lower.contains("merge conflict in ")
    {
        return GitErrorKind::GitSyncConflict;
    }

    // 2. Non-fast-forward / remote ahead
    if lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("updates were rejected because the remote contains work")
        || lower.contains("updates were rejected because the tip of your current branch is behind")
        || (lower.contains("failed to push some refs") && lower.contains("rejected"))
    {
        return GitErrorKind::GitRemoteAhead;
    }

    // 3. Explicit 403 / write permission denied (must precede generic auth checks)
    if lower.contains("returned error: 403")
        || lower.contains("403 forbidden")
        || lower.contains("write access to repository not granted")
        || lower.contains("you are not allowed to push")
        || lower.contains("permission to ") && lower.contains(" denied")
        || lower.contains("protected branch hook declined")
        || lower.contains("pre-receive hook declined")
    {
        return GitErrorKind::GitPermissionDenied;
    }

    // 4. Authentication required / invalid credentials / SSH key failure
    if lower.contains("terminal prompts disabled")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("authentication failed")
        || lower.contains("invalid username or token")
        || lower.contains("invalid username or password")
        || lower.contains("http basic: access denied")
        || lower.contains("returned error: 401")
        || lower.contains("401 unauthorized")
        || lower.contains("logon failed")
        || lower.contains("permission denied (publickey")
        || lower.contains("host key verification failed")
        || lower.contains("enter passphrase for key")
        || (is_ssh && lower.contains("could not read from remote repository"))
    {
        return GitErrorKind::GitAuthRequired;
    }

    // 5. Repository not found (404)
    if lower.contains("repository not found")
        || lower.contains("returned error: 404")
        || lower.contains("does not appear to be a git repository")
    {
        return GitErrorKind::GitRepoNotFound;
    }

    // 6. Network / TLS / proxy failures
    if lower.contains("could not resolve host")
        || lower.contains("failed to connect")
        || lower.contains("connection refused")
        || lower.contains("connection timed out")
        || lower.contains("operation timed out")
        || lower.contains("ssl certificate problem")
        || lower.contains("recv failure")
        || lower.contains("unable to access")
        || lower.contains("could not resolve proxy")
        || lower.contains("network is unreachable")
    {
        return GitErrorKind::GitNetworkError;
    }

    GitErrorKind::GitUnknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_https_and_strips_embedded_password() {
        let info = parse_remote_url("origin", "https://alice:secret@github.com/acme/demo.git");
        assert_eq!(info.protocol, "https");
        assert_eq!(info.host.as_deref(), Some("github.com"));
        assert_eq!(info.origin_key.as_deref(), Some("https://github.com"));
        assert_eq!(info.owner.as_deref(), Some("acme"));
        assert_eq!(info.repo.as_deref(), Some("demo"));
        assert_eq!(info.provider, "github");
        assert_eq!(info.default_username.as_deref(), Some("x-access-token"));
        assert!(!info.url.contains("secret"));
    }

    #[test]
    fn parses_self_hosted_gitlab_with_port_and_subgroups() {
        let info = parse_remote_url(
            "origin",
            "https://gitlab.corp.internal:8443/team/platform/api.git",
        );
        assert_eq!(info.protocol, "https");
        assert_eq!(info.host.as_deref(), Some("gitlab.corp.internal"));
        assert_eq!(info.port, Some(8443));
        assert_eq!(
            info.origin_key.as_deref(),
            Some("https://gitlab.corp.internal:8443")
        );
        assert_eq!(info.owner.as_deref(), Some("team/platform"));
        assert_eq!(info.repo.as_deref(), Some("api"));
        assert_eq!(info.provider, "gitlab");
        assert_eq!(
            info.token_url.as_deref(),
            Some("https://gitlab.corp.internal:8443/-/user_settings/personal_access_tokens")
        );
        assert!(info.supports_repo_create);
    }

    #[test]
    fn parses_custom_lan_http_git_server() {
        let info = parse_remote_url("origin", "http://192.168.1.50:3000/org/app.git");
        assert_eq!(info.protocol, "http");
        assert_eq!(info.origin_key.as_deref(), Some("http://192.168.1.50:3000"));
        assert_eq!(info.provider, "custom");
        assert_eq!(info.provider_label, "192.168.1.50");
        assert!(info.requires_username);
        assert!(!info.supports_device_flow);
    }

    #[test]
    fn parses_scp_ssh_and_computes_https_equivalent() {
        let info = parse_remote_url("origin", "git@gitee.com:myorg/project.git");
        assert_eq!(info.protocol, "ssh");
        assert_eq!(info.host.as_deref(), Some("gitee.com"));
        assert_eq!(info.origin_key.as_deref(), Some("https://gitee.com"));
        assert_eq!(
            info.https_equivalent_url.as_deref(),
            Some("https://gitee.com/myorg/project.git")
        );
        assert_eq!(info.provider, "gitee");
        assert!(info.requires_username);
    }

    #[test]
    fn parses_explicit_ssh_url() {
        let info = parse_remote_url("origin", "ssh://git@codeup.aliyun.com:22/org/repo.git");
        assert_eq!(info.protocol, "ssh");
        assert_eq!(info.host.as_deref(), Some("codeup.aliyun.com"));
        assert_eq!(info.provider, "codeup");
        assert_eq!(
            info.https_equivalent_url.as_deref(),
            Some("https://codeup.aliyun.com/org/repo.git")
        );
    }

    #[test]
    fn classifies_common_push_failures() {
        assert_eq!(
            classify_git_error(
                "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
                Some("https"),
            ),
            GitErrorKind::GitAuthRequired
        );
        assert_eq!(
            classify_git_error(
                "remote: HTTP Basic: Access denied. The provided password or token is incorrect",
                Some("https"),
            ),
            GitErrorKind::GitAuthRequired
        );
        assert_eq!(
            classify_git_error(
                "git@gitlab.com: Permission denied (publickey).",
                Some("ssh")
            ),
            GitErrorKind::GitAuthRequired
        );
        assert_eq!(
            classify_git_error(
                "remote: Permission to acme/demo.git denied to bob.\nfatal: unable to access 'https://github.com/acme/demo.git/': The requested URL returned error: 403",
                Some("https"),
            ),
            GitErrorKind::GitPermissionDenied
        );
        assert_eq!(
            classify_git_error(
                "! [rejected] main -> main (fetch first)\nerror: failed to push some refs to 'https://gitee.com/a/b.git'",
                Some("https"),
            ),
            GitErrorKind::GitRemoteAhead
        );
        assert_eq!(
            classify_git_error(
                "remote: Repository not found.\nfatal: repository 'https://github.com/a/missing.git/' not found",
                Some("https"),
            ),
            GitErrorKind::GitRepoNotFound
        );
        assert_eq!(
            classify_git_error(
                "fatal: unable to access 'https://git.internal/a/b.git/': Could not resolve host: git.internal",
                Some("https"),
            ),
            GitErrorKind::GitNetworkError
        );
    }

    #[test]
    fn normalizes_various_origin_inputs() {
        assert_eq!(
            normalize_http_origin("github.com").unwrap().0,
            "https://github.com"
        );
        assert_eq!(
            normalize_http_origin("https://gitlab.company.com:8443/a/b.git")
                .unwrap()
                .0,
            "https://gitlab.company.com:8443"
        );
        assert_eq!(
            normalize_http_origin("git@gitee.com:team/app.git")
                .unwrap()
                .0,
            "https://gitee.com"
        );
        assert_eq!(
            normalize_http_origin("http://10.0.0.5:3000/org/repo")
                .unwrap()
                .0,
            "http://10.0.0.5:3000"
        );
    }
}
