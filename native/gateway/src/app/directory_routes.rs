//! The directory / onboarding / UI-layout route cluster retired from
//! `src/directory/controller.js` (10 routes) and `src/directory/ui-layout.js`
//! (3 routes):
//!
//! * `GET|HEAD /api/fs/list`
//! * `GET|HEAD|POST /api/directories`
//! * `POST /api/onboarding/sample-workspace`
//! * `PUT /api/directories/order`
//! * `PATCH|DELETE /api/directories/:id`
//! * `POST /api/directories/:id/push`
//! * `GET|HEAD /api/directories/:id/uncommitted`
//! * `POST /api/directories/:id/commit`
//! * `GET|HEAD /api/ui-layout`
//! * `PUT /api/ui-layout/dir-order`
//! * `PUT /api/ui-layout/session-order/:dirId`
//!
//! Route validation and UI DTOs use core policy. The gateway owns the
//! directory table and layout and operates directly on repositories.

#![allow(clippy::result_large_err)]

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    path::{Component, Path, PathBuf},
    pin::Pin,
    sync::Arc,
};

use axum::body::Body;
use axum::http::{Method, Response};
use multicc_core::directory_routes::{
    apply_dir_order, apply_session_order, browse_entries, browse_selectable, is_home_or_above,
    merge_ok, normalize_layout, parse_porcelain, reorder_plan, service_error, service_status,
    stamp_updated_at, with_fields, UiKnown, MAX_ROLE_PROMPT,
};
use multicc_core::docs_memory_routes::iso_time;
use multicc_core::http_gate::query_value;
use multicc_core::js::format_f64;
use multicc_core::js::serde::{js_string, js_trim, truthy, truthy_opt};
use multicc_core::js::string::utf16_len;
use multicc_core::quota_routes::query_json;
use multicc_core::{
    durable_state,
    js::{self, JsString, JsValue as V},
    publication, quota_guard, random_id,
    session_records::{MutationError, RecordTables},
};
use serde_json::{json, Value};
use tokio::fs;

use super::directory_list::{self, base_branch, directory_json, git_run, push_state};
use super::git_auth;
use crate::app::express::{self, RequestCtx};
use crate::app::App;

#[path = "directory_readiness.rs"]
mod readiness;
#[path = "directory_sample.rs"]
mod sample;

pub(crate) type DestroySession =
    for<'a> fn(
        &'a App,
        &'a Value,
        bool,
    ) -> Pin<Box<dyn Future<Output = Result<(), Value>> + Send + 'a>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Route {
    FsList,
    DirsList,
    DirsCreate,
    SampleWorkspace,
    DirsOrder,
    DirUpdate,
    DirDelete,
    DirPush,
    DirPushInfo,
    DirSync,
    DirRemote,
    DirUncommitted,
    DirCommit,
    LayoutGet,
    LayoutDirOrder,
    LayoutSessionOrder,
    /// Express's automatic OPTIONS: the union of the methods registered on the
    /// exact path, with `HEAD` after each `GET`, in registration order.
    Options {
        allow: &'static str,
    },
}

#[derive(Clone, Copy)]
enum Seg {
    Lit(&'static str),
    Param,
}
use Seg::{Lit, Param};

struct Layer {
    segs: &'static [Seg],
    method: &'static str,
    kind: Route,
}

/// Registration order of the retired mounts: the ten controller routes, then
/// the three UI-layout routes appended by `src/directory/index.js`.
static LAYERS: &[Layer] = &[
    Layer {
        segs: &[Lit("fs"), Lit("list")],
        method: "GET",
        kind: Route::FsList,
    },
    Layer {
        segs: &[Lit("directories")],
        method: "GET",
        kind: Route::DirsList,
    },
    Layer {
        segs: &[Lit("directories")],
        method: "POST",
        kind: Route::DirsCreate,
    },
    Layer {
        segs: &[Lit("onboarding"), Lit("sample-workspace")],
        method: "POST",
        kind: Route::SampleWorkspace,
    },
    Layer {
        segs: &[Lit("directories"), Lit("order")],
        method: "PUT",
        kind: Route::DirsOrder,
    },
    Layer {
        segs: &[Lit("directories"), Param],
        method: "PATCH",
        kind: Route::DirUpdate,
    },
    Layer {
        segs: &[Lit("directories"), Param],
        method: "DELETE",
        kind: Route::DirDelete,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("push")],
        method: "POST",
        kind: Route::DirPush,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("push-info")],
        method: "GET",
        kind: Route::DirPushInfo,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("sync")],
        method: "POST",
        kind: Route::DirSync,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("remote")],
        method: "POST",
        kind: Route::DirRemote,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("uncommitted")],
        method: "GET",
        kind: Route::DirUncommitted,
    },
    Layer {
        segs: &[Lit("directories"), Param, Lit("commit")],
        method: "POST",
        kind: Route::DirCommit,
    },
    Layer {
        segs: &[Lit("ui-layout")],
        method: "GET",
        kind: Route::LayoutGet,
    },
    Layer {
        segs: &[Lit("ui-layout"), Lit("dir-order")],
        method: "PUT",
        kind: Route::LayoutDirOrder,
    },
    Layer {
        segs: &[Lit("ui-layout"), Lit("session-order"), Param],
        method: "PUT",
        kind: Route::LayoutSessionOrder,
    },
];

fn segments(path: &str) -> Option<Vec<&str>> {
    let rest = path.strip_prefix("/api/")?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() {
        return None;
    }
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.iter().any(|part| part.is_empty()) {
        return None;
    }
    Some(parts)
}

fn layer_matches(segs: &[Seg], parts: &[&str]) -> bool {
    segs.len() == parts.len()
        && segs.iter().zip(parts).all(|(seg, part)| match seg {
            Seg::Lit(name) => part.eq_ignore_ascii_case(name),
            Seg::Param => !part.is_empty(),
        })
}

pub fn claim(method: &Method, path: &str) -> Option<Route> {
    let parts = segments(path)?;
    if method.as_str() == "OPTIONS" {
        let allow = allow_for(&parts)?;
        return Some(Route::Options { allow });
    }
    let wanted = if method.as_str() == "HEAD" {
        "GET"
    } else {
        method.as_str()
    };
    LAYERS
        .iter()
        .find(|layer| layer.method == wanted && layer_matches(layer.segs, &parts))
        .map(|layer| layer.kind)
}

/// Express's automatic OPTIONS body and `Allow` header for this path.
/// This cluster's own share of Express's automatic `OPTIONS` `Allow` for the
/// front-door union across clusters (`super::OPTIONS_SOURCES`).
pub fn options_share(path: &str) -> Option<String> {
    let parts = segments(path)?;
    allow_for(&parts).map(str::to_string)
}

fn allow_for(parts: &[&str]) -> Option<&'static str> {
    let mut methods: Vec<&'static str> = Vec::new();
    let mut matched = false;
    for layer in LAYERS {
        if !layer_matches(layer.segs, parts) {
            continue;
        }
        matched = true;
        if !methods.contains(&layer.method) {
            methods.push(layer.method);
        }
        if layer.method == "GET" && !methods.contains(&"HEAD") {
            methods.push("HEAD");
        }
    }
    if !matched {
        return None;
    }
    Some(match methods.join(",").as_str() {
        "GET,HEAD" => "GET,HEAD",
        "GET,HEAD,POST" => "GET,HEAD,POST",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH,DELETE" => "PATCH,DELETE",
        // `/api/directories/order` is matched by the literal PUT layer and by
        // the `:id` PATCH/DELETE layers, exactly as Express unions them.
        "PUT,PATCH,DELETE" => "PUT,PATCH,DELETE",
        _ => "GET,HEAD",
    })
}

fn part<'a>(parts: &[&'a str], index: usize) -> &'a str {
    parts.get(index).copied().unwrap_or("")
}

fn param(ctx: &RequestCtx, raw: &str) -> Result<String, Response<Body>> {
    super::download::decode_uri_component(raw)
        .ok_or_else(|| express::error(ctx, 400, "Failed to decode param"))
}

fn ok(ctx: &RequestCtx, value: Value) -> Response<Body> {
    express::json(ctx, 200, &value, &[])
}

/// `send(res, r)` for a service refusal.
fn refusal(ctx: &RequestCtx, code: &str, message: &str, extra: Option<&Value>) -> Response<Body> {
    let status = service_status(code);
    let request_id = if status >= 500 {
        Some(ctx.ids.0.as_str())
    } else {
        None
    };
    express::json(
        ctx,
        status,
        &service_error(code, message, extra, request_id),
        &[],
    )
}

/// `wrap()`'s rejected-promise body.
fn internal_error(ctx: &RequestCtx) -> Response<Body> {
    refusal(ctx, "internal", "internal_error", None)
}

fn not_found(ctx: &RequestCtx) -> Response<Body> {
    refusal(ctx, "not_found", "directory not found", None)
}

/// `req.query[name]` as the JSON value Express would expose.
fn q(ctx: &RequestCtx, name: &str) -> Option<Value> {
    query_json(&query_value(&ctx.original_url, name))
}

fn trimmed_input(value: Option<&Value>) -> String {
    value
        .filter(|value| truthy(value))
        .map(|value| js_trim(&js_string(value)).to_owned())
        .unwrap_or_default()
}

fn expand_home(home: &Path, raw: &str) -> PathBuf {
    if raw == "~" {
        home.to_owned()
    } else if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        home.join(rest.trim_start_matches(std::path::is_separator))
    } else {
        PathBuf::from(raw)
    }
}

fn normalize_absolute(path: &Path) -> Result<PathBuf, String> {
    let absolute = std::path::absolute(path).map_err(|err| err.to_string())?;
    let mut result = PathBuf::new();
    for part in absolute.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            _ => result.push(part),
        }
    }
    Ok(result)
}

/// Resolve existing ancestor symlinks even when the leaf has not been created.
async fn real_path(path: &Path) -> Result<PathBuf, String> {
    let mut current = path;
    let mut tail = Vec::new();
    loop {
        match fs::canonicalize(current).await {
            Ok(mut resolved) => {
                for part in tail.into_iter().rev() {
                    resolved.push(part);
                }
                return Ok(resolved);
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(parent) = current.parent().filter(|p| !p.as_os_str().is_empty()) else {
                    return Ok(path.to_owned());
                };
                let name = current.file_name().ok_or("invalid path")?;
                // A dangling symlink is an existing entry. Do not reinterpret
                // it as a plain path underneath a trusted parent.
                if fs::symlink_metadata(current)
                    .await
                    .is_ok_and(|meta| meta.is_symlink())
                {
                    return Err(err.to_string());
                }
                tail.push(name);
                current = parent;
            }
            Err(err) => return Err(err.to_string()),
        }
    }
}

async fn load_value(path: PathBuf) -> Result<Option<Value>, String> {
    tokio::task::spawn_blocking(move || {
        durable_state::load_or_recover(&path).map(|value| value.as_ref().map(js::to_serde))
    })
    .await
    .map_err(|err| err.to_string())?
}

async fn save(root: &Path, name: &str, kind: &'static str, value: Value) -> Result<(), String> {
    let file = root.join(name);
    tokio::task::spawn_blocking(move || durable_state::save(&file, kind, &js::from_serde(&value)))
        .await
        .map_err(|err| err.to_string())?
}

/// The owner decides if a write is durable. On uncertainty, reload its
/// journal and verify the intended result without replaying domain effects.
async fn mutate_records<T: Send + 'static>(
    app: &App,
    kind: &'static str,
    apply: impl FnOnce(&mut RecordTables) -> Result<T, String> + Send + 'static,
    verify: impl FnOnce(&RecordTables) -> Option<T> + Send + 'static,
) -> Result<T, String> {
    let owner = app.session_records()?;
    tokio::task::spawn_blocking(move || match owner.transact(kind, apply) {
        Ok(result) => Ok(result),
        Err(
            err @ (MutationError::RefreshRequired(_)
            | MutationError::CommitUncertain(_)
            | MutationError::RecoveryRequired),
        ) => {
            owner.recover()?;
            owner.read(verify)?.ok_or_else(|| err.to_string())
        }
        Err(err) => Err(err.to_string()),
    })
    .await
    .map_err(|err| err.to_string())?
}

pub(crate) async fn directories(app: &App) -> Result<Vec<Value>, String> {
    directory_list::read_records(app, |tables| {
        tables.directories.values().map(directory_json).collect()
    })
    .await
}

type RegistryPaths = Vec<(Value, Value)>;

fn registry_paths(rows: &[Value]) -> RegistryPaths {
    rows.iter()
        .map(|row| (row["id"].clone(), row["path"].clone()))
        .collect()
}

/// Recheck the part of the directory snapshot used by filesystem validation.
fn check_registry_paths(tables: &RecordTables, expected: &RegistryPaths) -> Result<(), String> {
    let current = tables.directories.values().map(|row| {
        (
            row.get("id").map_or(Value::Null, js::to_serde),
            row.get("path").map_or(Value::Null, js::to_serde),
        )
    });
    if current.eq(expected.iter().cloned()) {
        Ok(())
    } else {
        Err("DIRECTORY_REGISTRY_CHANGED".into())
    }
}

pub(crate) struct WorkspaceDirectory {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) path: PathBuf,
    pub(crate) base_branch: String,
}

/// Structured, user-actionable workspace validation and Git worktree error.
/// Keeps a stable machine-readable `code` and a human-readable `message` while
/// preserving raw OS/Git output in `detail` for server logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceError {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
    pub(crate) detail: String,
}

impl std::fmt::Display for WorkspaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

pub(crate) fn format_project_label(name: &str, path: &str) -> String {
    let name = name.trim();
    let path = path.trim();
    match (name.is_empty(), path.is_empty()) {
        (false, false) => format!("项目「{name}」（{path}）"),
        (false, true) => format!("项目「{name}」"),
        (true, false) => format!("项目目录（{path}）"),
        (true, true) => "该项目目录".to_owned(),
    }
}

impl WorkspaceError {
    pub(crate) fn directory_not_found(dir_id: &str) -> Self {
        Self {
            status: 404,
            code: "workspace_directory_not_found",
            message:
                "找不到该项目目录记录（可能已从 MultiCC 中移除）。请在新的项目目录中重新发起对话。"
                    .into(),
            detail: format!("workspace_directory_not_found: {dir_id}"),
        }
    }

    pub(crate) fn directory_path_missing(
        name: &str,
        path: &str,
        detail: impl Into<String>,
    ) -> Self {
        let label = format_project_label(name, path);
        let message = if path.trim().is_empty() {
            format!(
                "{label}未配置有效路径。请在 MultiCC 中检查项目目录设置，或切换到其他项目目录。"
            )
        } else {
            format!(
                "{label}不存在，可能已被删除、移动或重命名。请恢复原目录，或在 MultiCC 中切换到新的项目目录。"
            )
        };
        Self {
            status: 409,
            code: "workspace_directory_path_missing",
            message,
            detail: detail.into(),
        }
    }

    pub(crate) fn directory_permission_denied(
        name: &str,
        path: &str,
        detail: impl Into<String>,
    ) -> Self {
        let label = format_project_label(name, path);
        Self {
            status: 409,
            code: "workspace_directory_permission_denied",
            message: format!(
                "无法访问{label}：权限不足。请检查目录权限或 macOS 完全磁盘访问权限。"
            ),
            detail: detail.into(),
        }
    }

    pub(crate) fn directory_home_or_above(name: &str, path: &Path) -> Self {
        let path_text = path.to_string_lossy();
        let label = format_project_label(name, &path_text);
        Self {
            status: 409,
            code: "workspace_directory_home_or_above",
            message: format!(
                "{label}不能是用户主目录（$HOME）或其上级目录，请在 MultiCC 中选择具体的项目子目录。"
            ),
            detail: format!("workspace_directory_home_or_above: {path_text}"),
        }
    }

    pub(crate) fn git_repo_missing(name: &str, path: &Path, detail: impl Into<String>) -> Self {
        let path_text = path.to_string_lossy();
        let label = format_project_label(name, &path_text);
        Self {
            status: 409,
            code: "workspace_git_repo_missing",
            message: format!(
                "{label}的 Git 仓库已丢失（可能项目目录被清空、删除或移至废纸篓）。请从废纸篓或备份恢复原目录，或在 MultiCC 中切换到新的项目目录。"
            ),
            detail: detail.into(),
        }
    }

    pub(crate) fn base_branch_missing(
        name: &str,
        path: &Path,
        base_branch: &str,
        detail: impl Into<String>,
    ) -> Self {
        let path_text = path.to_string_lossy();
        let label = format_project_label(name, &path_text);
        let branch = base_branch.trim();
        let message = if branch.is_empty() {
            format!(
                "{label}缺少基准分支配置（可能项目目录被清空或重新初始化）。请恢复原仓库，或在 MultiCC 中重新配置项目目录。"
            )
        } else {
            format!(
                "{label}缺少基准分支「{branch}」（可能项目目录被清空/重新初始化，或该分支已被删除/重命名）。请恢复原仓库或重建分支「{branch}」，或在 MultiCC 中切换到新的项目目录。"
            )
        };
        Self {
            status: 409,
            code: "workspace_base_branch_missing",
            message,
            detail: detail.into(),
        }
    }

    pub(crate) fn branch_missing(
        name: &str,
        path: &Path,
        branch: &str,
        detail: impl Into<String>,
    ) -> Self {
        let path_text = path.to_string_lossy();
        let label = format_project_label(name, &path_text);
        Self {
            status: 409,
            code: "workspace_branch_missing",
            message: format!(
                "{label}中找不到该会话的工作分支「{branch}」（可能仓库已被重新初始化或分支被清理）。请从备份恢复原仓库，或在新的会话中继续。"
            ),
            detail: detail.into(),
        }
    }

    pub(crate) fn worktree_missing(
        name: &str,
        repo: &Path,
        worktree: &Path,
        detail: impl Into<String>,
    ) -> Self {
        let repo_text = repo.to_string_lossy();
        let label = format_project_label(name, &repo_text);
        Self {
            status: 409,
            code: "workspace_worktree_missing",
            message: format!(
                "{label}中该会话的工作区目录（{}）已不存在（可能被手动删除）。请新建会话，或在恢复目录后重试。",
                worktree.display()
            ),
            detail: detail.into(),
        }
    }

    pub(crate) fn readiness_failed(name: &str, path: &Path, detail: String) -> Self {
        let path_text = path.to_string_lossy();
        let label = format_project_label(name, &path_text);
        let trimmed = detail.trim();
        let message = if trimmed.is_empty() {
            format!("{label}工作区环境检查失败，请检查项目目录与 Git 状态。")
        } else {
            format!("{label}工作区准备失败：{trimmed}")
        };
        Self {
            status: 409,
            code: "workspace_readiness_failed",
            message,
            detail,
        }
    }

    pub(crate) fn worktree_invalid(
        name: &str,
        repo: &Path,
        code: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        let repo_text = repo.to_string_lossy();
        let label = format_project_label(name, &repo_text);
        let detail = detail.into();
        let message = if code == "wake_sync_recovery_required" {
            format!("{label}的会话工作区同步状态需要恢复，请检查该工作区的 Git 状态后再试。")
        } else {
            format!(
                "{label}的会话工作区 Git 状态异常（{code}），可能目录或分支被外部修改。请检查仓库状态，或新建会话继续。"
            )
        };
        Self {
            status: 409,
            code,
            message,
            detail,
        }
    }

    pub(crate) fn internal(detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self {
            status: 500,
            code: "air_request_failed",
            message: "工作区操作失败，请检查项目目录状态或查看 MultiCC 日志。".into(),
            detail,
        }
    }

    pub(crate) fn from_worktree_error(
        name: &str,
        repo: &Path,
        branch: &str,
        worktree: &Path,
        raw: String,
    ) -> Self {
        let lower = raw.to_ascii_lowercase();
        if raw.starts_with("WORKTREE_BRANCH_MISSING") {
            return Self::branch_missing(name, repo, branch, raw);
        }
        if raw.starts_with("WORKTREE_PATH_MISSING") {
            return Self::worktree_missing(name, repo, worktree, raw);
        }
        if raw == "wake_sync_recovery_required" {
            return Self::worktree_invalid(name, repo, "wake_sync_recovery_required", raw);
        }
        if matches!(
            raw.as_str(),
            "WORKTREE_NOT_REGISTERED"
                | "WORKTREE_BRANCH_MISMATCH"
                | "WORKTREE_IDENTITY_CONFLICT"
                | "WORKTREE_HEAD_CHANGED"
        ) {
            return Self::worktree_invalid(name, repo, "workspace_worktree_invalid", raw);
        }
        if lower.contains("not a git repository") {
            return Self::git_repo_missing(name, repo, raw);
        }
        if lower.contains("no such file or directory") || lower.contains("os error 2") {
            if !repo.exists() {
                return Self::directory_path_missing(name, &repo.to_string_lossy(), raw);
            }
            return Self::worktree_missing(name, repo, worktree, raw);
        }
        if lower.contains("permission denied") || lower.contains("operation not permitted") {
            return Self::directory_permission_denied(name, &repo.to_string_lossy(), raw);
        }
        Self::worktree_invalid(name, repo, "workspace_worktree_invalid", raw)
    }

    pub(crate) fn from_materialize_error(
        name: &str,
        repo: &Path,
        base_branch: &str,
        worktree: &Path,
        raw: String,
    ) -> Self {
        let lower = raw.to_ascii_lowercase();
        if lower.contains("not a git repository")
            || raw == "workspace_repo_unavailable"
            || raw == "workspace_repo_mismatch"
        {
            return Self::git_repo_missing(name, repo, raw);
        }
        if lower.contains("needed a single revision")
            || lower.contains("not a valid ref")
            || lower.contains("unknown revision")
            || lower.contains("invalid reference")
            || lower.contains("bad revision")
        {
            return Self::base_branch_missing(name, repo, base_branch, raw);
        }
        if lower.contains("permission denied") || lower.contains("operation not permitted") {
            return Self::directory_permission_denied(name, &repo.to_string_lossy(), raw);
        }
        if lower.contains("no such file or directory") || lower.contains("os error 2") {
            if !repo.exists() {
                return Self::directory_path_missing(name, &repo.to_string_lossy(), raw);
            }
            return Self::worktree_missing(name, repo, worktree, raw);
        }
        Self::worktree_invalid(name, repo, "workspace_worktree_invalid", raw)
    }

    pub(crate) fn to_task_rule(&self) -> String {
        format!(
            "TASK_RULE:{}",
            json!({
                "code": self.code,
                "message": self.message,
                "status": self.status,
            })
        )
    }

    pub(crate) fn static_code(code: &str) -> &'static str {
        match code {
            "workspace_directory_not_found" => "workspace_directory_not_found",
            "workspace_directory_path_missing" => "workspace_directory_path_missing",
            "workspace_directory_permission_denied" => "workspace_directory_permission_denied",
            "workspace_directory_home_or_above" => "workspace_directory_home_or_above",
            "workspace_git_repo_missing" => "workspace_git_repo_missing",
            "workspace_base_branch_missing" => "workspace_base_branch_missing",
            "workspace_branch_missing" => "workspace_branch_missing",
            "workspace_worktree_missing" => "workspace_worktree_missing",
            "workspace_readiness_failed" => "workspace_readiness_failed",
            "workspace_worktree_invalid" => "workspace_worktree_invalid",
            "wake_sync_recovery_required" => "wake_sync_recovery_required",
            "workspace_busy" => "workspace_busy",
            "workspace_identity_conflict" => "workspace_identity_conflict",
            "invalid_worktree_branch" => "invalid_worktree_branch",
            "invalid_worktree_path" => "invalid_worktree_path",
            _ => "session_workspace_unavailable",
        }
    }
}

/// The caller acquires the admission fence before starting workspace operations.
pub(crate) async fn ensure_workspace_directory(
    app: &App,
    dir_id: &str,
) -> Result<WorkspaceDirectory, WorkspaceError> {
    // Directory updates and removal also acquire this lock. Session callers
    // may revalidate their persisted identity before publishing a binding.
    let _directory = app.directory_write.lock().await;
    let key = JsString::from(dir_id);
    let read_key = key.clone();
    let directory = directory_list::read_records(app, move |tables| {
        tables.directories.get(&read_key).cloned()
    })
    .await
    .map_err(WorkspaceError::internal)?
    .ok_or_else(|| WorkspaceError::directory_not_found(dir_id))?;
    let dir_name = match directory.get("name") {
        Some(V::String(name)) => name.to_string_lossy(),
        _ => String::new(),
    };
    let path_field = directory.get("path").cloned().ok_or_else(|| {
        WorkspaceError::directory_path_missing(&dir_name, "", "workspace_directory_path_missing")
    })?;
    let V::String(raw_path) = &path_field else {
        return Err(WorkspaceError::directory_path_missing(
            &dir_name,
            "",
            "workspace_directory_path_missing",
        ));
    };
    let raw_path = raw_path.to_string_lossy();
    if raw_path.is_empty() {
        return Err(WorkspaceError::directory_path_missing(
            &dir_name,
            "",
            "workspace_directory_path_missing",
        ));
    }
    let path = fs::canonicalize(&raw_path).await.map_err(|err| {
        let detail = format!("workspace_directory_path_missing: {err}");
        if err.kind() == std::io::ErrorKind::PermissionDenied {
            WorkspaceError::directory_permission_denied(&dir_name, &raw_path, detail)
        } else {
            WorkspaceError::directory_path_missing(&dir_name, &raw_path, detail)
        }
    })?;
    let home = real_path(&app.home_dir)
        .await
        .map_err(WorkspaceError::internal)?;
    if is_home_or_above(&path.to_string_lossy(), &home.to_string_lossy()) {
        return Err(WorkspaceError::directory_home_or_above(&dir_name, &path));
    }
    let already_initialized = directory.get("gitInitialized") == Some(&V::Bool(true));
    if already_initialized {
        match git_run(&path, &["rev-parse", "--is-inside-work-tree"]).await {
            Ok(out) if out.trim() == "true" => {}
            Ok(out) => {
                return Err(WorkspaceError::git_repo_missing(
                    &dir_name,
                    &path,
                    format!("workspace_git_repo_missing: rev-parse returned {out}"),
                ));
            }
            Err(err) if err.to_ascii_lowercase().contains("not a git repository") => {
                return Err(WorkspaceError::git_repo_missing(
                    &dir_name,
                    &path,
                    format!("workspace_git_repo_missing: {err}"),
                ));
            }
            Err(_) => {
                // Fall through to `ensure_ready` so specific git/permission diagnostics run.
            }
        }
    }
    let current_branch = readiness::ensure_ready(&path)
        .await
        .map_err(|err| WorkspaceError::readiness_failed(&dir_name, &path, err.message))?;
    let configured = directory.get("baseBranch").cloned();
    let base_branch = match &configured {
        Some(V::String(branch)) if !branch.is_empty() => branch.to_string_lossy(),
        _ => current_branch,
    };
    let reference = format!("refs/heads/{base_branch}");
    git_run(&path, &["show-ref", "--verify", "--hash", &reference])
        .await
        .map_err(|err| {
            WorkspaceError::base_branch_missing(
                &dir_name,
                &path,
                &base_branch,
                format!("workspace_base_branch_missing: {err}"),
            )
        })?;
    if directory.get("gitInitialized") != Some(&V::Bool(true))
        || directory.get("baseBranch") != Some(&V::from(base_branch.as_str()))
    {
        let fact = V::from(base_branch.as_str());
        let expected = fact.clone();
        let verify_path = path_field.clone();
        let verify_key = key.clone();
        mutate_records(
            app,
            "directory.ensure-ready",
            move |tables| {
                let row = tables
                    .directories
                    .get_mut(&key)
                    .ok_or("workspace_directory_not_found")?;
                if row.get("path") != Some(&path_field)
                    || row.get("baseBranch") != configured.as_ref()
                {
                    return Err("DIRECTORY_REGISTRY_CHANGED".into());
                }
                quota_guard::set(row, "baseBranch", fact);
                quota_guard::set(row, "gitInitialized", V::Bool(true));
                Ok(())
            },
            move |tables| {
                let row = tables.directories.get(&verify_key)?;
                (row.get("path") == Some(&verify_path)
                    && row.get("baseBranch") == Some(&expected)
                    && row.get("gitInitialized") == Some(&V::Bool(true)))
                .then_some(())
            },
        )
        .await
        .map_err(|err| {
            if err == "workspace_directory_not_found" {
                WorkspaceError::directory_not_found(dir_id)
            } else {
                WorkspaceError::internal(err)
            }
        })?;
    }
    Ok(WorkspaceDirectory {
        id: dir_id.to_owned(),
        name: dir_name,
        path,
        base_branch,
    })
}

fn server_error(ctx: &RequestCtx, err: String) -> Response<Body> {
    eprintln!("[multicc] directory operation failed: {err}");
    internal_error(ctx)
}

pub async fn handle(
    app: &Arc<App>,
    route: Route,
    ctx: &RequestCtx,
    body: &Value,
    destroy: DestroySession,
) -> Response<Body> {
    let _lock = if matches!(
        route,
        Route::Options { .. }
            | Route::FsList
            | Route::DirsList
            | Route::DirPushInfo
            | Route::DirUncommitted
            | Route::LayoutGet
    ) {
        None
    } else {
        Some(app.directory_write.lock().await)
    };
    let parts = segments(&ctx.path).unwrap_or_default();
    match route {
        Route::Options { allow } => super::options(ctx, allow),
        Route::FsList => fs_list(app, ctx).await,
        Route::DirsList => match directory_list::list(app).await {
            Ok(rows) => ok(ctx, rows),
            Err(err) => server_error(ctx, err),
        },
        Route::DirsCreate => match register(app, ctx, body, false).await {
            Ok(dir) => ok(ctx, dir),
            Err(response) => response,
        },
        Route::SampleWorkspace => sample_workspace(app, ctx).await,
        Route::DirsOrder => dirs_order(app, ctx, body).await,
        Route::LayoutGet | Route::LayoutDirOrder | Route::LayoutSessionOrder => {
            layout(app, ctx, route, part(&parts, 2), body).await
        }
        _ => {
            let id = match param(ctx, part(&parts, 1)) {
                Ok(id) => id,
                Err(response) => return response,
            };
            if route == Route::DirDelete {
                return dir_delete(app, ctx, &id, destroy).await;
            }
            let rows = match directories(app).await {
                Ok(rows) => rows,
                Err(err) => return server_error(ctx, err),
            };
            let Some(index) = rows.iter().position(|row| row["id"] == id) else {
                return not_found(ctx);
            };
            match route {
                Route::DirUpdate => dir_update(app, ctx, body, rows, index).await,
                Route::DirPush
                | Route::DirPushInfo
                | Route::DirSync
                | Route::DirRemote
                | Route::DirUncommitted
                | Route::DirCommit => dir_git(app, ctx, route, &rows[index], body).await,
                _ => unreachable!(),
            }
        }
    }
}

async fn is_dir(path: &Path) -> bool {
    fs::metadata(path).await.is_ok_and(|meta| meta.is_dir())
}

async fn fs_list(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let raw = trimmed_input(q(ctx, "path").as_ref());
    let requested = if raw.is_empty() {
        app.home_dir.clone()
    } else {
        expand_home(&app.home_dir, &raw)
    };
    let mut base = requested.as_path();
    let mut prefix = String::new();
    if !raw.is_empty() && !is_dir(base).await {
        prefix = base
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        base = base
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        if !is_dir(base).await {
            return ok(
                ctx,
                json!({"base":base, "parent":null, "selectable":false, "entries":[]}),
            );
        }
    }
    let read = async {
        let mut files = fs::read_dir(base).await?;
        let mut found = Vec::new();
        while let Some(file) = files.next_entry().await? {
            let kind = file.file_type().await?;
            let path = file.path();
            found.push(json!({"name":file.file_name().to_string_lossy(),
                "path":base.join(file.file_name()), "isDirectory":kind.is_dir(),
                "isSymbolicLink":kind.is_symlink(),
                "targetIsDirectory":kind.is_symlink() && is_dir(&path).await}));
        }
        Ok::<_, std::io::Error>(found)
    }
    .await;
    let entries = match read {
        Ok(entries) => entries,
        Err(err) => return refusal(ctx, "invalid", &format!("无法读取目录：{err}"), None),
    };
    let absolute = normalize_absolute(base);
    let selectable = match (absolute, real_path(&app.home_dir).await) {
        (Ok(absolute), Ok(home)) => real_path(&absolute).await.is_ok_and(|resolved| {
            browse_selectable(&resolved.to_string_lossy(), &home.to_string_lossy())
        }),
        _ => false,
    };
    let mut order: Vec<_> = (0..entries.len()).collect();
    order.sort_by_cached_key(|&index| {
        let name = entries[index]["name"].as_str().unwrap_or_default();
        (name.to_lowercase(), name.to_owned())
    });
    ok(
        ctx,
        json!({"base":base, "parent":base.parent().map(|p| {
        if p.as_os_str().is_empty() { Path::new(".") } else { p }
    }), "selectable":selectable, "entries":browse_entries(&entries, &order, &prefix)}),
    )
}

async fn validate_path(
    app: &App,
    ctx: &RequestCtx,
    raw: &str,
    rows: &[Value],
    exclude: Option<&str>,
    create: bool,
) -> Result<PathBuf, Response<Body>> {
    let invalid = |err: String| refusal(ctx, "invalid", &err, None);
    let path = normalize_absolute(&expand_home(&app.home_dir, raw)).map_err(invalid)?;
    let home = real_path(&app.home_dir).await.map_err(invalid)?;
    let resolved = real_path(&path).await.map_err(invalid)?;
    let ensure_safe = |resolved: &Path| {
        if is_home_or_above(&resolved.to_string_lossy(), &home.to_string_lossy()) {
            Err(refusal(
                ctx,
                "invalid",
                "不允许选择 $HOME 或更高层目录",
                None,
            ))
        } else {
            Ok(())
        }
    };
    ensure_safe(&resolved)?;
    match fs::metadata(&path).await {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(invalid(format!("路径不是目录: {}", path.display()))),
        Err(err) if create && err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(&path)
                .await
                .map_err(|err| invalid(format!("无法创建目录: {err}")))?;
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(invalid(format!("path does not exist: {}", path.display())));
        }
        Err(err) => return Err(invalid(err.to_string())),
    }
    let resolved = real_path(&path).await.map_err(invalid)?;
    ensure_safe(&resolved)?;
    for row in rows {
        if exclude.is_some() && row["id"].as_str() == exclude {
            continue;
        }
        if let Some(other) = row["path"].as_str() {
            if real_path(Path::new(other)).await.ok().as_ref() == Some(&resolved) {
                return Err(invalid(format!(
                    "该路径已被目录 \"{}\" 登记，不允许重复",
                    js_string(&row["name"])
                )));
            }
        }
    }
    Ok(path)
}

fn ready_failure(ctx: &RequestCtx, error: readiness::Failure) -> Response<Body> {
    let extra = error.fix.map(|fix| json!({"fix":fix}));
    refusal(ctx, "invalid", &error.message, extra.as_ref())
}

async fn register(
    app: &App,
    ctx: &RequestCtx,
    body: &Value,
    sample: bool,
) -> Result<Value, Response<Body>> {
    let name = trimmed_input(body.get("name"));
    let raw = trimmed_input(body.get("path"));
    if name.is_empty() || raw.is_empty() {
        return Err(refusal(ctx, "invalid", "name and path required", None));
    }
    let rows = directories(app)
        .await
        .map_err(|err| server_error(ctx, err))?;
    let path = validate_path(
        app,
        ctx,
        &raw,
        &rows,
        None,
        body["create"] == true || body["create"] == "true",
    )
    .await?;
    let branch = readiness::ensure_ready(&path)
        .await
        .map_err(|err| ready_failure(ctx, err))?;
    publish_directory(app, &rows, &name, &path, branch, sample)
        .await
        .map_err(|err| server_error(ctx, err))
}

async fn publish_directory(
    app: &App,
    rows: &[Value],
    name: &str,
    path: &Path,
    branch: String,
    sample: bool,
) -> Result<Value, String> {
    let id = random_id::random_uuid_v4().map_err(|err| err.to_string())?;
    let mut dir = json!({"id":id, "name":name, "path":path, "createdAt":iso_time(super::now_ms())});
    if sample {
        dir["sample"] = json!(true);
    }
    dir["baseBranch"] = json!(branch);
    dir["gitInitialized"] = json!(true);
    let expected_paths = registry_paths(rows);
    let record = js::from_serde(&dir);
    let expected = record.clone();
    let key = JsString::from(id.as_str());
    mutate_records(
        app,
        "directory.register",
        move |tables| {
            check_registry_paths(tables, &expected_paths)?;
            if tables.directories.insert(record)?.is_some() {
                return Err("directory id already exists".into());
            }
            Ok(())
        },
        move |tables| (tables.directories.get(&key) == Some(&expected)).then_some(()),
    )
    .await?;
    seed_shared_memory(app, &id).await;
    Ok(dir)
}

fn user_data(app: &App) -> PathBuf {
    if app.data_root == app.package_root {
        app.home_dir.join(".multicc")
    } else {
        app.data_root.clone()
    }
}

async fn seed_shared_memory(app: &App, id: &str) {
    let memories = std::env::var_os("MULTICC_MEMORY_ROOT")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| app.package_root.join("memories"));
    let skills = app.package_root.join("skills");
    let dir = memories.join(id).join("_shared");
    let result = tokio::task::spawn_blocking(move || {
        multicc_core::curated_memory::rules::Rules::load(&skills)?.seed(&dir)
    })
    .await;
    match result {
        Ok(Ok(_)) => {}
        Ok(Err(err)) => eprintln!("[multicc/memory] shared seed {id} failed: {err}"),
        Err(err) => eprintln!("[multicc/memory] shared seed {id} interrupted: {err}"),
    }
}

/// Call after replaying the existing state journal and legacy state migration.
pub(crate) async fn initialize(app: &App) -> Result<(), String> {
    let _lock = app.directory_write.lock().await;
    let owner = app.session_records()?;
    // The owner remembers whether the file existed before startup recovery.
    if !owner.boot_report().needs_default_directory {
        return Ok(());
    }
    if directory_list::read_records(app, |tables| {
        !tables.directories.is_empty()
            || tables.sessions.values().any(|row| {
                row.get("id") != Some(&V::from("__aux__"))
                    && row.get("type") != Some(&V::from("aux"))
            })
    })
    .await?
    {
        return Ok(());
    }
    let path = user_data(app).join("workspaces").join("default");
    let home = real_path(&app.home_dir).await?;
    let target = real_path(&path).await?;
    if is_home_or_above(&target.to_string_lossy(), &home.to_string_lossy()) {
        return Err("不允许选择 $HOME 或更高层目录".into());
    }
    fs::create_dir_all(&path)
        .await
        .map_err(|err| format!("无法创建目录: {err}"))?;
    let target = real_path(&path).await?;
    if is_home_or_above(&target.to_string_lossy(), &home.to_string_lossy()) {
        return Err("不允许选择 $HOME 或更高层目录".into());
    }
    let branch = readiness::ensure_ready(&path)
        .await
        .map_err(|err| err.message)?;
    publish_directory(app, &[], "我的工作区", &path, branch, false).await?;
    Ok(())
}

async fn sample_workspace(app: &App, ctx: &RequestCtx) -> Response<Body> {
    let path = user_data(app).join("samples").join("getting-started");
    let created = match sample::ensure(&path).await {
        Ok(created) => created,
        Err(err) => return server_error(ctx, err.to_string()),
    };
    let rows = match directories(app).await {
        Ok(rows) => rows,
        Err(err) => return server_error(ctx, err),
    };
    let resolved = match real_path(&path).await {
        Ok(resolved) => resolved,
        Err(err) => return server_error(ctx, err),
    };
    for row in &rows {
        if let Some(old) = row["path"].as_str() {
            if real_path(Path::new(old)).await.ok().as_ref() == Some(&resolved) {
                let dir = if row["sample"] == true {
                    row.clone()
                } else {
                    let key = JsString::from(js_string(&row["id"]));
                    match patch_directory(
                        app,
                        key,
                        "directory.sample",
                        vec![("sample", V::Bool(true))],
                        Some(registry_paths(&rows)),
                    )
                    .await
                    {
                        Ok(dir) => dir,
                        Err(err) => return server_error(ctx, err),
                    }
                };
                return ok(
                    ctx,
                    with_fields(
                        &dir,
                        vec![("reused", json!(true)), ("createdFiles", json!(created))],
                    ),
                );
            }
        }
    }
    let body = json!({"name":sample::NAME, "path":path, "create":true});
    match register(app, ctx, &body, true).await {
        Ok(dir) => ok(
            ctx,
            with_fields(
                &dir,
                vec![("reused", json!(false)), ("createdFiles", json!(created))],
            ),
        ),
        Err(response) => response,
    }
}

fn directory_ids(tables: &RecordTables) -> Vec<JsString> {
    tables
        .directories
        .values()
        .map(|row| js::js_to_string(row.get("id").unwrap_or(&V::Undefined)))
        .collect()
}

fn directory_order(input: &[Value], known: &[JsString]) -> Vec<JsString> {
    let explicit_ids: Vec<_> = known
        .iter()
        .filter(|id| id.is_well_formed())
        .map(JsString::to_string_lossy)
        .collect();
    let mut order: Vec<_> = reorder_plan(input, &explicit_ids)
        .into_iter()
        .map(JsString::from)
        .collect();
    let selected: HashSet<_> = order.iter().cloned().collect();
    order.extend(known.iter().filter(|id| !selected.contains(*id)).cloned());
    order
}

fn order_result(ids: &[JsString]) -> Value {
    let ids: Vec<_> = ids
        .iter()
        .map(|id| js::to_serde(&V::String(id.clone())))
        .collect();
    json!({"ok":true, "ids":ids})
}

async fn dirs_order(app: &App, ctx: &RequestCtx, body: &Value) -> Response<Body> {
    let Some(input) = body["ids"].as_array().cloned() else {
        return refusal(ctx, "invalid", "ids array required", None);
    };
    let verify_order = input.clone();
    let saved = mutate_records(
        app,
        "directory.reorder",
        move |tables| {
            let order = directory_order(&input, &directory_ids(tables));
            for id in &order {
                let row = tables
                    .directories
                    .remove(id)
                    .ok_or("directory disappeared during reorder")?;
                tables.directories.insert(row)?;
            }
            Ok(order_result(&order))
        },
        move |tables| {
            let current = directory_ids(tables);
            (directory_order(&verify_order, &current) == current).then(|| order_result(&current))
        },
    )
    .await;
    match saved {
        Ok(result) => ok(ctx, result),
        Err(err) => server_error(ctx, err),
    }
}

async fn patch_directory(
    app: &App,
    key: JsString,
    kind: &'static str,
    changes: Vec<(&'static str, V)>,
    paths: Option<RegistryPaths>,
) -> Result<Value, String> {
    let verify_key = key.clone();
    let expected = changes.clone();
    mutate_records(
        app,
        kind,
        move |tables| {
            if let Some(paths) = &paths {
                check_registry_paths(tables, paths)?;
            }
            let row = tables
                .directories
                .get_mut(&key)
                .ok_or("directory not found")?;
            for (name, value) in changes {
                quota_guard::set(row, name, value);
            }
            Ok(directory_json(row))
        },
        move |tables| {
            let row = tables.directories.get(&verify_key)?;
            expected
                .iter()
                .all(|(name, value)| row.get(name) == Some(value))
                .then(|| directory_json(row))
        },
    )
    .await
}

async fn dir_update(
    app: &App,
    ctx: &RequestCtx,
    body: &Value,
    rows: Vec<Value>,
    index: usize,
) -> Response<Body> {
    let dir = &rows[index];
    let key = JsString::from(js_string(&dir["id"]));
    let mut changes = Vec::new();
    if truthy_opt(body.get("name")) {
        changes.push(("name", V::from(trimmed_input(body.get("name")))));
    }
    if let Some(role) = body.get("rolePrompt") {
        let prompt = if role.is_null() {
            String::new()
        } else {
            js_string(role)
        };
        if utf16_len(&prompt) > MAX_ROLE_PROMPT {
            return refusal(ctx, "invalid", "rolePrompt too long (max 40000)", None);
        }
        let prompt = js_trim(&prompt);
        changes.push((
            "rolePrompt",
            if prompt.is_empty() {
                V::Null
            } else {
                V::from(prompt)
            },
        ));
    }
    let mut paths = None;
    let mut invalidate = None;
    if truthy_opt(body.get("path")) {
        let path = match validate_path(
            app,
            ctx,
            &trimmed_input(body.get("path")),
            &rows,
            dir["id"].as_str(),
            false,
        )
        .await
        {
            Ok(path) => path,
            Err(response) => return response,
        };
        let old = Path::new(dir["path"].as_str().unwrap_or_default());
        let previous = real_path(old).await.ok();
        let next = real_path(&path).await.ok();
        if previous != next {
            let branch = match readiness::ensure_ready(&path).await {
                Ok(branch) => branch,
                Err(err) => return ready_failure(ctx, err),
            };
            changes.extend([
                ("path", js::from_serde(&json!(path))),
                ("baseBranch", V::from(branch)),
                ("gitInitialized", V::Bool(true)),
            ]);
            paths = Some(registry_paths(&rows));
            invalidate = Some(old.to_owned());
        }
    }
    match patch_directory(app, key, "directory.update", changes, paths).await {
        Ok(dir) => {
            if let Some(old) = invalidate {
                app.git_push_states.invalidate(&old).await;
            }
            ok(ctx, dir)
        }
        Err(err) => server_error(ctx, err),
    }
}

async fn directory_for_delete(app: &App, id: &str) -> Result<Option<Value>, String> {
    let owner = app.session_records()?;
    let key = JsString::from(id);
    tokio::task::spawn_blocking(move || {
        let read = || owner.read(|tables| tables.directories.get(&key).map(js::to_serde));
        match read() {
            Err(err) if err == MutationError::RecoveryRequired.to_string() => {
                owner.recover()?;
                read()
            }
            result => result,
        }
    })
    .await
    .map_err(|err| err.to_string())?
}

/// Order members so their shared checkout is still present when they are
/// removed. The session owner checks references outside this directory.
fn member_deletion_order(members: &[Value]) -> Option<Vec<&Value>> {
    let by_id: HashMap<_, _> = members
        .iter()
        .enumerate()
        .filter_map(|(index, member)| member["id"].as_str().map(|id| (id, index)))
        .collect();
    let owners: Vec<_> = members
        .iter()
        .map(|member| {
            member["workspaceOwnerSessionId"]
                .as_str()
                .and_then(|id| by_id.get(id).copied())
        })
        .collect();
    let mut remaining_references = vec![0; members.len()];
    for owner in owners.iter().flatten() {
        remaining_references[*owner] += 1;
    }
    let mut ready: VecDeque<_> = remaining_references
        .iter()
        .enumerate()
        .filter_map(|(index, &count)| (count == 0).then_some(index))
        .collect();
    let mut ordered = Vec::with_capacity(members.len());
    while let Some(index) = ready.pop_front() {
        ordered.push(&members[index]);
        if let Some(owner) = owners[index] {
            remaining_references[owner] -= 1;
            if remaining_references[owner] == 0 {
                ready.push_back(owner);
            }
        }
    }
    (ordered.len() == members.len()).then_some(ordered)
}

async fn dir_delete(
    app: &App,
    ctx: &RequestCtx,
    id: &str,
    destroy: DestroySession,
) -> Response<Body> {
    let directory = match directory_for_delete(app, id).await {
        Ok(Some(directory)) => directory,
        Ok(None) => return not_found(ctx),
        Err(err) => return server_error(ctx, err),
    };
    // 03 records the deletion of each member and its cleanup plan on the
    // directory in the same 01 transaction. Replay any interrupted cleanup
    // before deciding the parent can be removed.
    if let Err(err) = super::session_routes::retry_directory_cleanup(app, id).await {
        return refusal(ctx, "invalid", &js_string(&err["error"]), Some(&err));
    }
    let force = q(ctx, "force") == Some(json!("1"));
    let key = JsString::from(id);
    let member_dir = V::String(key.clone());
    let members: Vec<Value> = match directory_list::read_records(app, move |tables| {
        tables.list_by_dir(&member_dir).map(js::to_serde).collect()
    })
    .await
    {
        Ok(members) => members,
        Err(err) => return server_error(ctx, err),
    };
    if !members.is_empty() && !force {
        let ids: Vec<_> = members.iter().map(|session| &session["id"]).collect();
        return refusal(
            ctx,
            "invalid",
            &format!(
                "directory has {} session(s); pass ?force=1 to delete them too",
                members.len()
            ),
            Some(&json!({"sessions":ids})),
        );
    }
    let Some(ordered) = member_deletion_order(&members) else {
        let error = "directory sessions have circular workspace references";
        return refusal(
            ctx,
            "invalid",
            error,
            Some(&json!({
                "ok":false,"blocked":true,"code":"shell_workspace_referenced",
                "reasons":["shell_workspace_referenced"],"error":error
            })),
        );
    };
    for member in ordered {
        if let Err(err) = destroy(app, member, force).await {
            return refusal(ctx, "invalid", &js_string(&err["error"]), Some(&err));
        }
    }
    let dir_id = id.to_owned();
    let verify_key = key.clone();
    let saved = mutate_records(
        app,
        "directory.delete",
        move |tables| {
            super::session_routes::check_directory_removal(tables, &dir_id)?;
            tables
                .directories
                .remove(&key)
                .ok_or("directory not found")?;
            Ok(())
        },
        move |tables| {
            (tables.directories.get(&verify_key).is_none()
                && tables.list_by_dir(&V::String(verify_key)).next().is_none())
            .then_some(())
        },
    )
    .await;
    if let Err(err) = saved {
        if matches!(
            err.as_str(),
            "directory still has sessions" | "directory still has pending session cleanup"
        ) {
            return refusal(ctx, "invalid", &err, None);
        }
        return refusal(ctx, "internal", &format!("persist failed: {err}"), None);
    }
    if let Some(path) = directory["path"].as_str() {
        app.git_push_states.invalidate(Path::new(path)).await;
    }
    ok(ctx, json!({"ok":true, "removedSessions":members.len()}))
}

async fn directory_event(app: &App, dir: &Value, kind: &str, detail: String) {
    let Some(id) = dir["id"].as_str().filter(|id| {
        !id.is_empty()
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
    }) else {
        return;
    };
    let event = json!({"ts":super::now_ms(), "type":kind, "sessionId":null, "sessionLabel":null, "detail":detail});
    let root = app.data_root.clone();
    let workspace = app.workspace_stream.clone();
    let id = id.to_owned();
    let event_id = id.clone();
    let result = tokio::task::spawn_blocking(move || {
        super::workspace_stream::append(&workspace, &root, &event_id, event)
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => eprintln!("[multicc] directory event write failed for {id}: {err}"),
        Err(err) => eprintln!("[multicc] directory event task failed for {id}: {err}"),
    }
}

async fn dir_git(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    dir: &Value,
    body: &Value,
) -> Response<Body> {
    let error = |message: String| refusal(ctx, "invalid", &message, None);
    let path = Path::new(dir["path"].as_str().unwrap_or_default());
    let real = match fs::canonicalize(path).await {
        Ok(real) => real,
        Err(err) => return error(err.to_string()),
    };
    let lock = directory_list::repo_lock(&real).await;
    let _permit = lock.lock().await;
    if route == Route::DirUncommitted {
        return match git_run(path, &["status", "--porcelain"]).await {
            Ok(out) => ok(ctx, json!({"files":parse_porcelain(&out)})),
            Err(err) => error(err),
        };
    }
    let branch = match dir["baseBranch"]
        .as_str()
        .filter(|branch| !branch.is_empty())
    {
        Some(branch) => branch.to_owned(),
        None => base_branch(path).await,
    };
    let mut before = push_state(path, &branch).await;
    if route == Route::DirPushInfo {
        let remote_name = before["remote"].as_str();
        let inspected = git_auth::inspect_repo_remote(app, path, remote_name).await;
        let remote_json = inspected
            .as_ref()
            .map(|(info, saved)| git_auth::remote_info_json(app, info, saved.as_ref()))
            .unwrap_or(Value::Null);
        let credentials = app.git_credentials.list_public().unwrap_or_default();
        let creatable_hosts: Vec<Value> = credentials
            .iter()
            .filter(|item| item["supportsRepoCreate"] == true)
            .cloned()
            .collect();
        return ok(
            ctx,
            json!({
                "ok": true,
                "pushState": before,
                "remote": remote_json,
                "githubDeviceFlowAvailable": app.git_credentials.github_oauth_client_id().is_some(),
                "creatableHosts": creatable_hosts,
                "presets": multicc_core::git_remote::provider_presets(),
            }),
        );
    }
    if route == Route::DirRemote {
        let action = trimmed_input(body.get("action"));
        let remote_name = {
            let requested = trimmed_input(body.get("name"));
            if requested.is_empty() {
                "origin".to_owned()
            } else {
                requested
            }
        };
        if !remote_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return error("remote 名称格式无效".into());
        }
        let (target_url, created_web_url) = if action == "create" {
            let origin_key = trimmed_input(body.get("originKey"));
            let repo_name = trimmed_input(body.get("repoName"));
            let private = body.get("private").and_then(Value::as_bool).unwrap_or(true);
            let description = trimmed_input(body.get("description"));
            match git_auth::create_remote_repo(app, &origin_key, &repo_name, private, &description)
                .await
            {
                Ok(pair) => pair,
                Err(err) => return error(err),
            }
        } else {
            let raw_url = trimmed_input(body.get("url"));
            match multicc_core::git_remote::validate_remote_url(&raw_url) {
                Ok(url) => (url, None),
                Err(err) => return error(err),
            }
        };
        let existing = git_run(path, &["remote"]).await.unwrap_or_default();
        let exists = existing.lines().any(|line| line.trim() == remote_name);
        let set_res = if exists {
            git_run(
                path,
                &["remote", "set-url", "--", &remote_name, &target_url],
            )
            .await
        } else {
            git_run(path, &["remote", "add", "--", &remote_name, &target_url]).await
        };
        if let Err(err) = set_res {
            return error(err);
        }
        app.git_push_states.invalidate(path).await;
        let after = push_state(path, &branch).await;
        let inspected = git_auth::inspect_repo_remote(app, path, Some(&remote_name)).await;
        let remote_json = inspected
            .as_ref()
            .map(|(info, saved)| git_auth::remote_info_json(app, info, saved.as_ref()))
            .unwrap_or(Value::Null);
        directory_event(
            app,
            dir,
            "remote_updated",
            format!(
                "{remote_name} → {}",
                multicc_core::git_remote::redact_remote_url(&target_url)
            ),
        )
        .await;
        return ok(
            ctx,
            json!({
                "ok": true,
                "remote": remote_json,
                "webUrl": created_web_url,
                "pushState": after,
            }),
        );
    }
    if route == Route::DirSync {
        if before["available"] != true {
            return error("当前目录没有可同步的分支".into());
        }
        if before["hasRemote"] != true {
            return error("未设置 remote".into());
        }
        let remote = before["remote"].as_str().unwrap_or("origin");
        let remote_branch = before["remoteBranch"].as_str().unwrap_or(&branch);
        let inspected = git_auth::inspect_repo_remote(app, path, Some(remote)).await;
        let remote_url = inspected.as_ref().map(|(info, _)| info.url.as_str());
        let remote_pair = inspected
            .as_ref()
            .map(|(info, saved)| (info, saved.as_ref()));
        if let Err(err) = git_auth::git_run_for_remote(
            app,
            path,
            remote_url,
            &["fetch", "--", remote, remote_branch],
        )
        .await
        {
            return git_auth::structured_git_error(app, ctx, &err, remote_pair, None);
        }
        let use_merge = trimmed_input(body.get("mode")) == "merge";
        let pull_res = if use_merge {
            git_auth::git_run_for_remote(
                app,
                path,
                remote_url,
                &["pull", "--no-rebase", "--", remote, remote_branch],
            )
            .await
        } else {
            git_auth::git_run_for_remote(
                app,
                path,
                remote_url,
                &[
                    "pull",
                    "--rebase",
                    "--autostash",
                    "--",
                    remote,
                    remote_branch,
                ],
            )
            .await
        };
        if let Err(err) = pull_res {
            let conflicts: Vec<String> = git_run(path, &["diff", "--name-only", "--diff-filter=U"])
                .await
                .unwrap_or_default()
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect();
            let kind = multicc_core::git_remote::classify_git_error(
                &err,
                inspected.as_ref().map(|(i, _)| i.protocol.as_str()),
            );
            if !conflicts.is_empty()
                || kind == multicc_core::git_remote::GitErrorKind::GitSyncConflict
            {
                if use_merge {
                    let _ = git_run(path, &["merge", "--abort"]).await;
                } else {
                    let _ = git_run(path, &["rebase", "--abort"]).await;
                }
                return git_auth::structured_git_error(
                    app,
                    ctx,
                    &err,
                    remote_pair,
                    Some(&conflicts),
                );
            }
            return git_auth::structured_git_error(app, ctx, &err, remote_pair, None);
        }
        app.git_push_states.invalidate(path).await;
        let after = push_state(path, &branch).await;
        directory_event(
            app,
            dir,
            "synced",
            format!("同步远端 {remote}/{remote_branch}"),
        )
        .await;
        return ok(
            ctx,
            json!({"ok": true, "synced": true, "before": before, "after": after}),
        );
    }
    let status = if route == Route::DirCommit {
        match git_run(path, &["status", "--porcelain"]).await {
            Ok(status) => {
                before["dirty"] = json!(status.lines().count());
                status
            }
            Err(err) => return error(err),
        }
    } else {
        String::new()
    };
    if route == Route::DirPush {
        if before["available"] != true {
            return error("当前目录没有可推送的分支".into());
        }
        if before["hasRemote"] != true {
            return error("未设置 remote".into());
        }
        let ahead = before["ahead"].as_u64().unwrap_or_default();
        let after = if ahead > 0 {
            let remote = before["remote"].as_str().unwrap_or_default();
            let remote_branch = before["remoteBranch"].as_str().unwrap_or_default();
            let inspected = git_auth::inspect_repo_remote(app, path, Some(remote)).await;
            let remote_url = inspected.as_ref().map(|(info, _)| info.url.as_str());
            let remote_pair = inspected
                .as_ref()
                .map(|(info, saved)| (info, saved.as_ref()));
            let result = if before["upstreamConfigured"] == true {
                let refspec = format!("refs/heads/{branch}:refs/heads/{remote_branch}");
                git_auth::git_run_for_remote(
                    app,
                    path,
                    remote_url,
                    &["push", "--", remote, &refspec],
                )
                .await
            } else {
                git_auth::git_run_for_remote(
                    app,
                    path,
                    remote_url,
                    &["push", "--set-upstream", "--", remote, &branch],
                )
                .await
            };
            if let Err(err) = result {
                return git_auth::structured_git_error(app, ctx, &err, remote_pair, None);
            }
            app.git_push_states.invalidate(path).await;
            push_state(path, &branch).await
        } else {
            before.clone()
        };
        let detail = if ahead > 0 {
            format!(
                "{ahead} 个提交 → {}/{}",
                js_string(&before["remote"]),
                js_string(&before["remoteBranch"])
            )
        } else {
            "无待推送提交".into()
        };
        directory_event(app, dir, "pushed", detail).await;
        return ok(
            ctx,
            merge_ok(&json!({"pushed":ahead > 0, "before":before, "after":after})),
        );
    }
    let dirty = before["dirty"].as_f64().unwrap_or_default();
    if dirty == 0.0 {
        return ok(
            ctx,
            json!({"ok":true, "committed":false, "pushState":before}),
        );
    }
    let message = match trimmed_input(body.get("message")) {
        message if !message.is_empty() => message,
        _ => publication::quick_commit_message(&status),
    };
    if let Err(err) = git_run(path, &["add", "-A"]).await {
        return error(err);
    }
    if let Err(err) = git_run(path, &["commit", "-m", &message]).await {
        return error(err);
    }
    app.git_push_states.invalidate(path).await;
    let after = push_state(path, &branch).await;
    let count = match (after["ahead"].as_f64(), before["ahead"].as_f64()) {
        (Some(after), Some(before)) if after > before => after - before,
        _ => dirty,
    };
    directory_event(
        app,
        dir,
        "committed",
        format!("提交 {} 个未提交改动", format_f64(count)),
    )
    .await;
    ok(ctx, json!({"ok":true, "committed":true, "pushState":after}))
}

async fn layout(
    app: &App,
    ctx: &RequestCtx,
    route: Route,
    raw_id: &str,
    body: &Value,
) -> Response<Body> {
    let order = &body["order"];
    if route != Route::LayoutGet && !order.is_array() {
        let kind = if route == Route::LayoutDirOrder {
            "directory"
        } else {
            "session"
        };
        return express::json(
            ctx,
            400,
            &json!({"error":format!("order must be an array of {kind} ids")}),
            &[],
        );
    }
    let raw = match load_value(app.data_root.join("ui-layout.json")).await {
        Ok(value) => value.unwrap_or(Value::Null),
        Err(err) => {
            eprintln!("[multicc/ui-layout] unreadable layout file: {err}");
            Value::Null
        }
    };
    let mut doc = normalize_layout(&raw, None);
    let known = match directory_list::read_records(app, |tables| {
        let mut known = UiKnown::default();
        for row in tables.directories.values() {
            if let Some(V::String(id)) = row.get("id") {
                known.dir_ids.insert(id.to_string_lossy());
            }
        }
        for row in tables.sessions.values() {
            if let (Some(V::String(dir)), Some(V::String(id))) = (row.get("dirId"), row.get("id")) {
                known
                    .session_ids
                    .entry(dir.to_string_lossy())
                    .or_default()
                    .insert(id.to_string_lossy());
            }
        }
        known
    })
    .await
    {
        Ok(known) => known,
        Err(err) => return server_error(ctx, err),
    };
    match route {
        Route::LayoutDirOrder => apply_dir_order(&mut doc, order, &known.dir_ids),
        Route::LayoutSessionOrder => {
            let dir = match param(ctx, raw_id) {
                Ok(dir) => dir,
                Err(response) => return response,
            };
            if !apply_session_order(&mut doc, &dir, order, &known) {
                return express::json(ctx, 404, &json!({"error":"directory not found"}), &[]);
            }
        }
        _ => {}
    }
    if route != Route::LayoutGet {
        stamp_updated_at(&mut doc, &iso_time(super::now_ms()));
        if let Err(err) = save(&app.data_root, "ui-layout.json", "ui-layout", doc.clone()).await {
            return server_error(ctx, err);
        }
    }
    ok(
        ctx,
        json!({"ok":true, "layout":normalize_layout(&doc, Some(&known))}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cascade_removes_all_checkout_borrowers_before_the_owner() {
        let members = [
            json!({"id":"owner"}),
            json!({"id":"middle","workspaceOwnerSessionId":"owner"}),
            json!({"id":"leaf","workspaceOwnerSessionId":"middle"}),
            json!({"id":"sibling","workspaceOwnerSessionId":"owner"}),
        ];
        let ids: Vec<_> = member_deletion_order(&members)
            .unwrap()
            .into_iter()
            .map(|member| member["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["leaf", "sibling", "middle", "owner"]);
    }

    #[test]
    fn cascade_rejects_circular_checkout_references() {
        let members = [
            json!({"id":"independent"}),
            json!({"id":"a","workspaceOwnerSessionId":"b"}),
            json!({"id":"b","workspaceOwnerSessionId":"a"}),
        ];
        assert!(member_deletion_order(&members).is_none());
    }

    fn allow(method: &str, path: &str) -> Option<&'static str> {
        match claim(&Method::from_bytes(method.as_bytes()).unwrap(), path) {
            Some(Route::Options { allow }) => Some(allow),
            _ => None,
        }
    }

    #[test]
    fn claims_the_thirteen_paths_and_their_automatic_options() {
        let cases = [
            ("GET", "/api/fs/list", Route::FsList),
            ("HEAD", "/api/fs/list", Route::FsList),
            ("GET", "/api/directories", Route::DirsList),
            ("HEAD", "/api/directories", Route::DirsList),
            ("POST", "/api/directories", Route::DirsCreate),
            (
                "POST",
                "/api/onboarding/sample-workspace",
                Route::SampleWorkspace,
            ),
            ("PUT", "/api/directories/order", Route::DirsOrder),
            ("PATCH", "/api/directories/d1", Route::DirUpdate),
            ("DELETE", "/api/directories/d1", Route::DirDelete),
            ("POST", "/api/directories/d1/push", Route::DirPush),
            (
                "GET",
                "/api/directories/d1/uncommitted",
                Route::DirUncommitted,
            ),
            (
                "HEAD",
                "/api/directories/d1/uncommitted",
                Route::DirUncommitted,
            ),
            ("POST", "/api/directories/d1/commit", Route::DirCommit),
            ("GET", "/api/ui-layout", Route::LayoutGet),
            ("HEAD", "/api/ui-layout", Route::LayoutGet),
            ("PUT", "/api/ui-layout/dir-order", Route::LayoutDirOrder),
            (
                "PUT",
                "/api/ui-layout/session-order/d1",
                Route::LayoutSessionOrder,
            ),
        ];
        for (method, path, expected) in cases {
            assert_eq!(
                claim(&Method::from_bytes(method.as_bytes()).unwrap(), path),
                Some(expected),
                "{method} {path}"
            );
        }
        assert_eq!(allow("OPTIONS", "/api/fs/list"), Some("GET,HEAD"));
        assert_eq!(allow("OPTIONS", "/api/directories"), Some("GET,HEAD,POST"));
        assert_eq!(
            allow("OPTIONS", "/api/onboarding/sample-workspace"),
            Some("POST")
        );
        assert_eq!(
            allow("OPTIONS", "/api/directories/order"),
            Some("PUT,PATCH,DELETE")
        );
        assert_eq!(
            allow("OPTIONS", "/api/directories/d1"),
            Some("PATCH,DELETE")
        );
        assert_eq!(allow("OPTIONS", "/api/directories/d1/push"), Some("POST"));
        assert_eq!(
            allow("OPTIONS", "/api/directories/d1/uncommitted"),
            Some("GET,HEAD")
        );
        assert_eq!(allow("OPTIONS", "/api/ui-layout"), Some("GET,HEAD"));
        assert_eq!(allow("OPTIONS", "/api/ui-layout/dir-order"), Some("PUT"));
        assert_eq!(
            allow("OPTIONS", "/api/ui-layout/session-order/d1"),
            Some("PUT")
        );
        assert_eq!(allow("OPTIONS", "/api/fs"), None);
    }

    #[test]
    fn literal_segments_are_case_insensitive_and_trailing_slash_is_optional() {
        assert_eq!(
            claim(&Method::from_bytes(b"GET").unwrap(), "/API/Fs/List"),
            None,
            "the /api/ prefix itself is case-sensitive"
        );
        assert_eq!(
            claim(&Method::from_bytes(b"GET").unwrap(), "/api/FS/LIST"),
            Some(Route::FsList)
        );
        assert_eq!(
            claim(&Method::from_bytes(b"GET").unwrap(), "/api/fs/list/"),
            Some(Route::FsList)
        );
        assert_eq!(
            claim(
                &Method::from_bytes(b"PUT").unwrap(),
                "/api/Directories/Order"
            ),
            Some(Route::DirsOrder)
        );
        assert_eq!(
            claim(&Method::from_bytes(b"GET").unwrap(), "/api/fs/list//"),
            None
        );
    }

    #[test]
    fn the_literal_order_route_wins_for_put_and_patch_order_is_the_404() {
        assert_eq!(
            claim(
                &Method::from_bytes(b"PUT").unwrap(),
                "/api/directories/order"
            ),
            Some(Route::DirsOrder)
        );
        // `PATCH /api/directories/order` is the retired `:id = "order"` update,
        // which answered 404 `directory not found`.
        assert_eq!(
            claim(
                &Method::from_bytes(b"PATCH").unwrap(),
                "/api/directories/order"
            ),
            Some(Route::DirUpdate)
        );
        assert_eq!(
            claim(
                &Method::from_bytes(b"DELETE").unwrap(),
                "/api/directories/order"
            ),
            Some(Route::DirDelete)
        );
        // A bare `PATCH /api/directories/:id` claim must not swallow a trailing
        // segment: those paths belong to other clusters.
        assert_eq!(
            claim(
                &Method::from_bytes(b"PATCH").unwrap(),
                "/api/directories/d1/extra"
            ),
            None
        );
    }

    #[test]
    fn the_directory_claims_do_not_shadow_session_admin_or_memory_routes() {
        // Shapes owned by session-admin, docs-memory and voice-gateway.
        let foreign = [
            ("GET", "/api/directories/d1/sessions"),
            ("POST", "/api/directories/d1/sessions"),
            ("GET", "/api/directories/d1/workspace"),
            ("GET", "/api/directories/d1/memo"),
            ("PUT", "/api/directories/d1/memo"),
            ("POST", "/api/directories/d1/memo/send"),
            ("GET", "/api/directories/d1/events"),
            ("POST", "/api/directories/d1/voice-gateway"),
            ("GET", "/api/directories/d1/voice-gateway/status"),
        ];
        for (method, path) in foreign {
            assert_eq!(
                claim(&Method::from_bytes(method.as_bytes()).unwrap(), path),
                None,
                "{method} {path} must stay with its own cluster"
            );
        }
        // Our three literals are the only 3-segment claims on this prefix.
        assert_eq!(
            claim(
                &Method::from_bytes(b"POST").unwrap(),
                "/api/directories/d1/push"
            ),
            Some(Route::DirPush)
        );
        assert_eq!(
            claim(
                &Method::from_bytes(b"POST").unwrap(),
                "/api/directories/d1/commit"
            ),
            Some(Route::DirCommit)
        );
        assert_eq!(
            claim(
                &Method::from_bytes(b"GET").unwrap(),
                "/api/directories/d1/uncommitted"
            ),
            Some(Route::DirUncommitted)
        );
    }

    #[test]
    fn workspace_error_formats_actionable_chinese_messages_and_classifies_git_errors() {
        let missing_dir = WorkspaceError::directory_path_missing(
            "驾驶舱项目",
            "/tmp/deleted-project",
            "No such file or directory",
        );
        assert_eq!(missing_dir.status, 409);
        assert_eq!(missing_dir.code, "workspace_directory_path_missing");
        assert!(missing_dir.message.contains("驾驶舱项目"));
        assert!(missing_dir.message.contains("/tmp/deleted-project"));
        assert!(missing_dir.message.contains("不存在"));

        let missing_branch = WorkspaceError::base_branch_missing(
            "驾驶舱项目",
            Path::new("/tmp/repo"),
            "sprint/default",
            "fatal: 'refs/heads/sprint/default' - not a valid ref",
        );
        assert_eq!(missing_branch.status, 409);
        assert_eq!(missing_branch.code, "workspace_base_branch_missing");
        assert!(missing_branch.message.contains("驾驶舱项目"));
        assert!(missing_branch.message.contains("sprint/default"));

        let lost_repo = WorkspaceError::git_repo_missing(
            "驾驶舱项目",
            Path::new("/tmp/repo"),
            "fatal: not a git repository",
        );
        assert_eq!(lost_repo.status, 409);
        assert_eq!(lost_repo.code, "workspace_git_repo_missing");
        assert!(lost_repo.message.contains("Git 仓库已丢失"));

        let branch_missing = WorkspaceError::from_worktree_error(
            "驾驶舱项目",
            Path::new("/tmp/repo"),
            "multicc/s1",
            Path::new("/tmp/repo/.multicc-worktrees/s1"),
            "WORKTREE_BRANCH_MISSING: fatal: not a valid ref".into(),
        );
        assert_eq!(branch_missing.code, "workspace_branch_missing");
        assert!(branch_missing.message.contains("multicc/s1"));

        let mat_missing_base = WorkspaceError::from_materialize_error(
            "驾驶舱项目",
            Path::new("/tmp/repo"),
            "sprint/default",
            Path::new("/tmp/repo/.multicc-worktrees/s1"),
            "fatal: Needed a single revision".into(),
        );
        assert_eq!(mat_missing_base.code, "workspace_base_branch_missing");
        assert!(mat_missing_base.message.contains("sprint/default"));

        let mat_no_git = WorkspaceError::from_materialize_error(
            "驾驶舱项目",
            Path::new("/tmp/repo"),
            "main",
            Path::new("/tmp/repo/.multicc-worktrees/s1"),
            "fatal: not a git repository (or any of the parent directories): .git".into(),
        );
        assert_eq!(mat_no_git.code, "workspace_git_repo_missing");

        let rule = missing_branch.to_task_rule();
        let parsed: Value = serde_json::from_str(rule.strip_prefix("TASK_RULE:").unwrap()).unwrap();
        assert_eq!(parsed["code"], "workspace_base_branch_missing");
        assert_eq!(parsed["status"], 409);
        assert_eq!(parsed["message"], missing_branch.message);
    }
}
