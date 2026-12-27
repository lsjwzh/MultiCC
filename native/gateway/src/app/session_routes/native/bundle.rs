//! Session bundle export and import handlers for `session_routes::native`.

use std::path::PathBuf;

use multicc_core::{
    js::{self, JsString, JsValue as V},
    session_records::iso_timestamp_now,
    task_domain::text,
};
use serde_json::{json, Map, Value};

use crate::app::session_routes::zip_bundle;
use crate::app::App;
use crate::ws_chat_native::lifecycle as owner;

use super::{blocking, create_record, fail, memory_root};

fn safe_bundle_memory_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0'])
        && !name.contains("..")
        && (!cfg!(windows) || multicc_core::windows_tools::valid_filename(name))
}

pub(in crate::app::session_routes) struct ExportedBundle {
    pub(in crate::app::session_routes) envelope: Value,
    pub(in crate::app::session_routes) exported_at: String,
    pub(in crate::app::session_routes) cli: String,
    pub(in crate::app::session_routes) message_count: usize,
    pub(in crate::app::session_routes) memory_file_count: usize,
    pub(in crate::app::session_routes) scope_counts: Map<String, Value>,
    pub(in crate::app::session_routes) skill_count: usize,
    pub(in crate::app::session_routes) asset_count: usize,
    pub(in crate::app::session_routes) asset_bytes: u64,
    pub(in crate::app::session_routes) include_context: bool,
    pub(in crate::app::session_routes) has_git_bundle: bool,
    pub(in crate::app::session_routes) git_note: Option<String>,
    pub(in crate::app::session_routes) extra_zip_entries:
        Vec<multicc_core::handoff_zip::ZipInputEntry>,
}

pub(in crate::app::session_routes) async fn export_bundle_full(
    app: &App,
    id: &str,
    query: &Value,
    for_zip: bool,
) -> Result<ExportedBundle, String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
    use multicc_core::handoff_env;

    owner::check_id(id)?;
    let session = owner::read_record(app, id).await?;
    if session.is_null() {
        return Err(fail(404, "session not found"));
    }
    if matches!(session["type"].as_str(), Some("aux" | "gateway")) {
        return Err(fail(400, "system session cannot be bundled"));
    }
    let passphrase = query["passphrase"].as_str().unwrap_or("");
    if passphrase.chars().count() < 6 {
        return Err(fail(
            400,
            "passphrase required (≥6 chars) — use ?passphrase=...",
        ));
    }

    let mut opts = zip_bundle::parse_export_options(query);
    let all_messages: Vec<Value> = owner::read_history(app, id)
        .await
        .unwrap_or_default()
        .iter()
        .map(js::to_serde)
        .collect();
    let carried_messages = if opts.include_context {
        all_messages.clone()
    } else {
        Vec::new()
    };
    let message_count = carried_messages.len();

    let dir_id = text(&session["dirId"]).to_owned();
    let directory = if dir_id.is_empty() {
        Value::Null
    } else {
        owner::read_directory(app, &dir_id)
            .await
            .unwrap_or(Value::Null)
    };
    let mem_root = memory_root(app);
    let home_dir = app.home_dir.clone();
    let package_root = app.package_root.clone();
    let passphrase_owned = passphrase.to_owned();
    let session_id_owned = id.to_owned();
    let cli = session["cli"].as_str().unwrap_or("claude").to_owned();
    let cli_inner = cli.clone();
    let task_id = session["taskBoundTaskId"]
        .as_str()
        .or_else(|| session["taskState"]["taskId"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let branch = session["branch"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let worktree_path = session["worktreePath"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let dir_path = directory["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let dir_name = directory["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let base_branch = directory["baseBranch"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let exported_at = iso_timestamp_now();
    let exported_at_inner = exported_at.clone();
    let include_context = opts.include_context;
    let include_git = opts.include_git;
    if !include_context {
        opts.scopes.retain(|scope| scope != "session");
    }

    let session_meta = json!({
        "id": session["id"],
        "dirId": session["dirId"],
        "label": session["label"],
        "cli": session["cli"],
        "kind": session["kind"],
        "model": session["model"],
        "effort": session["effort"],
        "agent": session["agent"],
        "rolePrompt": session["rolePrompt"],
        "claudeWorkflow": session["claudeWorkflow"],
        "preferSubtasks": session["preferSubtasks"],
        "branch": session["branch"],
        "worktreePath": session["worktreePath"],
        "createdAt": session["createdAt"],
    });

    let built = blocking(move || {
        let limits = handoff_env::Limits {
            builtin: zip_bundle::load_builtin_rule_text(&package_root),
            ..handoff_env::Limits::default()
        };

        // 1) Multi-scope memory waterfall.
        let memory_scopes = zip_bundle::collect_memory_waterfall(
            &mem_root,
            &dir_id,
            &session_id_owned,
            &cli_inner,
            task_id.as_deref(),
            &opts.scopes,
            &limits,
        );
        let memory_files = memory_scopes
            .get("session")
            .and_then(|s| s.get("files"))
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let memory_file_count = memory_files.len();
        let scope_counts = zip_bundle::scope_file_counts(&memory_scopes);

        // 2) Referenced local assets from chat messages.
        let all_messages_val = Value::Array(all_messages);
        let assets = if include_context {
            handoff_env::collect_assets(&all_messages_val, &std::env::temp_dir(), &limits)
        } else {
            json!({ "files": [], "skipped": [], "totalBytes": 0, "truncated": false })
        };

        // 3) Referenced skills from installed inventory.
        let mut project_roots: Vec<PathBuf> = Vec::new();
        if let Some(p) = dir_path.as_ref() {
            project_roots.push(p.clone());
        }
        if let Some(wt) = worktree_path.as_ref() {
            if !project_roots.contains(wt) {
                project_roots.push(wt.clone());
            }
        }
        let skills = zip_bundle::collect_referenced_skills(
            &home_dir,
            &package_root,
            &project_roots,
            &memory_scopes,
            &all_messages_val,
            &opts,
            &limits,
        );

        // 4) Git bundle of commits unique to this session worktree.
        let (git_export, git_note) = if !include_git {
            (None, "git payload skipped by request (?git=0)".to_owned())
        } else if let Some(wt) = worktree_path.as_deref() {
            zip_bundle::try_create_git_bundle(wt, branch.as_deref(), base_branch.as_deref())
        } else {
            (
                None,
                "no worktree/branch on disk — bundle has no git payload".to_owned(),
            )
        };
        let has_git_bundle = git_export.is_some();

        // 5) Context dependencies (repo remote, branch, CLAUDE.md / AGENTS.md).
        let repo_remote =
            zip_bundle::read_repo_remote(dir_path.as_deref().or(worktree_path.as_deref()));
        let project_docs =
            zip_bundle::read_project_docs(worktree_path.as_deref().or(dir_path.as_deref()));
        let context_deps = json!({
            "dirName": dir_name,
            "dirPath": dir_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "baseBranch": base_branch,
            "repoRemote": repo_remote,
            "projectDocs": project_docs,
        });
        let layers = json!({
            "env": true,
            "context": include_context,
            "code": has_git_bundle,
        });

        let skill_count = skills.len();
        let (asset_count, asset_bytes, extra_zip_entries, bundle_payload) = if for_zip {
            let git_bytes = git_export.as_deref();
            let (zip_skills, zip_assets, git_bundle_zip, extra_entries) =
                zip_bundle::prepare_zip_references(
                    &skills,
                    &assets,
                    git_bytes,
                    Some(git_note.as_str()),
                );
            let a_count = zip_assets["files"].as_array().map(Vec::len).unwrap_or(0);
            let a_bytes = zip_assets["totalBytes"].as_u64().unwrap_or(0);
            let payload = json!({
                "v": 3,
                "version": 1,
                "exportedAt": exported_at_inner,
                "meta": session_meta,
                "sessionMeta": session_meta,
                "messages": carried_messages,
                "memoryFiles": memory_files,
                "memoryScopes": memory_scopes,
                "skills": zip_skills,
                "assets": zip_assets,
                "contextDeps": context_deps,
                "layers": layers,
                "gitBundleZip": git_bundle_zip,
                "gitBundleNote": git_note,
            });
            (a_count, a_bytes, extra_entries, payload)
        } else {
            let a_count = assets["files"].as_array().map(Vec::len).unwrap_or(0);
            let a_bytes = assets["totalBytes"].as_u64().unwrap_or(0);
            let git_b64 = git_export.as_deref().map(|g| B64.encode(g));
            let payload = json!({
                "v": 2,
                "version": 1,
                "exportedAt": exported_at_inner,
                "meta": session_meta,
                "sessionMeta": session_meta,
                "messages": carried_messages,
                "memoryFiles": memory_files,
                "memoryScopes": memory_scopes,
                "skills": skills,
                "assets": assets,
                "contextDeps": context_deps,
                "layers": layers,
                "gitBundleB64": git_b64,
                "gitBundleNote": git_note,
            });
            (a_count, a_bytes, Vec::new(), payload)
        };

        let counts = json!({
            "messages": message_count,
            "memoryFiles": memory_file_count,
            "scopes": scope_counts,
            "skills": skill_count,
            "assets": asset_count,
            "assetBytes": asset_bytes,
        });
        let envelope = zip_bundle::seal_bundle_envelope(
            &passphrase_owned,
            &session_id_owned,
            &bundle_payload,
            Some(counts),
        )?;

        Ok((
            envelope,
            memory_file_count,
            scope_counts,
            skill_count,
            asset_count,
            asset_bytes,
            has_git_bundle,
            Some(git_note),
            extra_zip_entries,
        ))
    })
    .await?;

    let (
        envelope,
        memory_file_count,
        scope_counts,
        skill_count,
        asset_count,
        asset_bytes,
        has_git_bundle,
        git_note,
        extra_zip_entries,
    ) = built;

    Ok(ExportedBundle {
        envelope,
        exported_at,
        cli,
        message_count,
        memory_file_count,
        scope_counts,
        skill_count,
        asset_count,
        asset_bytes,
        include_context,
        has_git_bundle,
        git_note,
        extra_zip_entries,
    })
}

pub(super) async fn export_bundle(app: &App, id: &str, query: &Value) -> Result<Value, String> {
    export_bundle_full(app, id, query, false)
        .await
        .map(|bundle| bundle.envelope)
}

pub(in crate::app::session_routes) async fn import_bundle(
    app: &App,
    body: &Value,
) -> Result<Value, String> {
    import_bundle_with_zip(app, body, None).await
}

pub(in crate::app::session_routes) async fn import_bundle_with_zip(
    app: &App,
    body: &Value,
    zip_entries: Option<std::collections::HashMap<String, Vec<u8>>>,
) -> Result<Value, String> {
    use base64::{engine::general_purpose::STANDARD as B64, Engine as _};

    let salt_b64 = body["salt"].as_str().unwrap_or("");
    let iv_b64 = body["iv"].as_str().unwrap_or("");
    let ct_b64 = body["ct"].as_str().unwrap_or("");
    let tag_b64 = body["tag"].as_str().unwrap_or("");
    if salt_b64.is_empty() || iv_b64.is_empty() || ct_b64.is_empty() || tag_b64.is_empty() {
        return Err(fail(400, "missing bundle fields (salt/iv/ct/tag)"));
    }
    let passphrase = body["passphrase"].as_str().unwrap_or("");
    if passphrase.is_empty() {
        return Err(fail(400, "passphrase required"));
    }
    let salt = B64
        .decode(salt_b64)
        .map_err(|_| fail(400, "invalid bundle salt"))?;
    let iv_vec = B64
        .decode(iv_b64)
        .map_err(|_| fail(400, "invalid bundle iv"))?;
    let ct = B64
        .decode(ct_b64)
        .map_err(|_| fail(400, "invalid bundle ct"))?;
    let tag_vec = B64
        .decode(tag_b64)
        .map_err(|_| fail(400, "invalid bundle tag"))?;
    let iv: [u8; 12] = iv_vec
        .try_into()
        .map_err(|_| fail(400, "invalid bundle iv length"))?;
    let tag: [u8; 16] = tag_vec
        .try_into()
        .map_err(|_| fail(400, "invalid bundle tag length"))?;

    let passphrase_owned = passphrase.to_owned();
    let (payload, git_bundle_bytes): (Value, Option<Vec<u8>>) = blocking(move || {
        let plain =
            multicc_core::session_bundle::open(passphrase_owned.as_bytes(), &salt, iv, ct, tag)
                .map_err(|_| fail(400, "decrypt failed: wrong passphrase or corrupted bundle"))?;
        let mut parsed = serde_json::from_slice::<Value>(&plain)
            .map_err(|_| fail(400, "invalid decrypted bundle payload"))?;
        let git_bytes = match zip_entries.as_ref() {
            Some(entries) => zip_bundle::rehydrate_zip_payload(&mut parsed, entries),
            None => parsed
                .get("gitBundleB64")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .and_then(|b64| B64.decode(b64).ok())
                .filter(|b| !b.is_empty()),
        };
        Ok((parsed, git_bytes))
    })
    .await?;

    let meta = payload
        .get("sessionMeta")
        .or_else(|| payload.get("meta"))
        .cloned()
        .unwrap_or_else(|| json!({}));
    let target_session_id = body["targetSessionId"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let env_only = body["envOnly"] == true
        || body["envOnly"] == 1
        || body["envOnly"].as_str() == Some("1")
        || body["envOnly"].as_str() == Some("true");
    let label_override = body["label"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let target_provider = body
        .get("targetProviderId")
        .and_then(Value::as_str)
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let requested_dir_id = body["dirId"]
        .as_str()
        .map(js::js_trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (mode, target_record): (&str, Option<Value>) = if env_only {
        ("env", None)
    } else if let Some(target_id) = target_session_id {
        owner::check_id(&target_id)?;
        let existing = owner::read_record(app, &target_id).await?;
        if existing.is_null() {
            return Err(fail(404, "session not found"));
        }
        if matches!(existing["type"].as_str(), Some("aux" | "gateway")) {
            return Err(fail(400, "system session cannot receive an import"));
        }
        ("merge", Some(existing))
    } else {
        let dir_id = requested_dir_id
            .as_deref()
            .ok_or_else(|| fail(400, "dirId is required when creating an imported session"))?;
        let records = app.session_records()?;
        let dir_key = JsString::from(dir_id);
        let dir_exists = blocking(move || Ok(records.directory(&dir_key)?.is_some())).await?;
        if !dir_exists {
            return Err(fail(404, "target directory not found"));
        }
        let label = label_override.unwrap_or_else(|| {
            meta["label"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|l| format!("{l} · imported"))
                .unwrap_or_else(|| "imported".to_owned())
        });
        let mut create_input = json!({
            "cli": meta["cli"].as_str().filter(|s| !s.is_empty()).unwrap_or("claude"),
            "kind": "chat",
            "label": label,
        });
        for key in [
            "model",
            "effort",
            "agent",
            "rolePrompt",
            "claudeWorkflow",
            "preferSubtasks",
        ] {
            if let Some(val) = meta.get(key).filter(|v| !v.is_null()) {
                create_input[key] = val.clone();
            }
        }
        if let Some(provider) = target_provider {
            create_input["provider"] = json!(provider);
        }
        let (record, _) = create_record(app, dir_id, create_input, true, None).await?;
        ("create", Some(record))
    };

    let session_id = target_record
        .as_ref()
        .and_then(|r| r["id"].as_str().map(str::to_owned));
    let target_dir_id = target_record
        .as_ref()
        .and_then(|r| r["dirId"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or(requested_dir_id);
    let target_directory = match target_dir_id.as_deref() {
        Some(dir_id) => owner::read_directory(app, dir_id)
            .await
            .unwrap_or(Value::Null),
        None => Value::Null,
    };
    let target_dir_path = target_directory["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let target_worktree_path = target_record
        .as_ref()
        .and_then(|r| r["worktreePath"].as_str())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let mem_base = memory_root(app);
    let agents_skills_dir = app.home_dir.join(".agents").join("skills");
    let merge_mode = mode == "merge";
    let sid_opt = session_id.clone();
    let dir_id_opt = target_dir_id.clone();

    let (
        pending_history_rows,
        written_memory_files,
        memory_scopes_report,
        skill_results,
        assets_restored,
        assets_skipped,
        assets_bytes,
        git_outcome,
    ) = blocking(move || {
        let cli = meta["cli"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("claude");
        let session_mem_dir = match (dir_id_opt.as_deref(), sid_opt.as_deref()) {
            (Some(d), Some(s)) if !d.is_empty() && !s.is_empty() => {
                Some(mem_base.join(d).join("sessions").join(s))
            }
            _ => None,
        };
        let provenance = json!({
            "sessionId": meta["id"],
            "label": meta["label"],
            "cli": cli,
            "exportedAt": payload["exportedAt"],
        });

        // 1) Multi-scope memory restore (machine / cli / shared / project / task).
        let mut memory_scopes_report = match payload.get("memoryScopes") {
            Some(scopes) if scopes.is_object() => zip_bundle::restore_memory_scopes_to_disk(
                scopes,
                &mem_base,
                dir_id_opt.as_deref(),
                session_mem_dir.as_deref(),
                cli,
                &provenance,
            ),
            _ => json!({}),
        };

        // 2) Skills restore (non-clobber into ~/.agents/skills).
        let skill_results = match payload.get("skills") {
            Some(skills) => zip_bundle::restore_handoff_skills(skills, &agents_skills_dir),
            None => json!([]),
        };

        // 3) Session-scoped context: session memory files, assets, chat history, git.bundle, HANDOFF.md.
        let mut pending_history_rows: Vec<V> = Vec::new();
        let mut written_session_files: Vec<String> = Vec::new();
        let mut asset_mapping = json!([]);
        let mut assets_restored = 0usize;
        let mut assets_skipped = 0usize;
        let mut assets_bytes = 0u64;

        let git_outcome = if sid_opt.is_some() {
            // 3a) Session memoryFiles (supports v1 flat map + v2/v3 memoryScopes.session.files object or array).
            let mut raw_memory = payload["memoryFiles"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            if raw_memory.is_empty() {
                if let Some(scope_files) = payload
                    .get("memoryScopes")
                    .and_then(|s| s.get("session"))
                    .and_then(|s| s.get("files"))
                {
                    if let Some(obj) = scope_files.as_object() {
                        for (name, content) in obj {
                            if content.is_string() {
                                raw_memory.insert(name.clone(), content.clone());
                            }
                        }
                    } else if let Some(arr) = scope_files.as_array() {
                        for item in arr {
                            if let (Some(name), Some(content)) = (
                                item.get("name").and_then(Value::as_str),
                                item.get("content").and_then(Value::as_str),
                            ) {
                                raw_memory
                                    .insert(name.to_owned(), Value::String(content.to_owned()));
                            }
                        }
                    }
                }
            }
            let mut skipped_session_files = Vec::new();
            if !raw_memory.is_empty() {
                if let Some(target_dir) = session_mem_dir.as_deref() {
                    std::fs::create_dir_all(target_dir).map_err(|e| e.to_string())?;
                    for (name, content) in raw_memory {
                        if !safe_bundle_memory_name(&name) {
                            skipped_session_files
                                .push(json!({"name":name,"reason":"unsafe file name"}));
                            continue;
                        }
                        let Some(text_content) = content.as_str() else {
                            continue;
                        };
                        let target = target_dir.join(&name);
                        // On case-insensitive volumes this can already be a previously
                        // restored file with a different spelling, including task memory.
                        if cfg!(windows) && target.try_exists().map_err(|e| e.to_string())? {
                            skipped_session_files
                                .push(json!({"name":name,"reason":"already exists locally"}));
                            continue;
                        }
                        multicc_core::state_file::write_text_atomic(
                            &target,
                            text_content,
                            0o600,
                            0o700,
                        )
                        .map_err(|e| e.to_string())?;
                        written_session_files.push(name);
                    }
                }
            }
            if !written_session_files.is_empty() || !skipped_session_files.is_empty() {
                if let Some(report_obj) = memory_scopes_report.as_object_mut() {
                    report_obj.insert(
                        "session".to_owned(),
                        json!({
                            "written": written_session_files,
                            "skipped": skipped_session_files,
                        }),
                    );
                }
            }

            // 3b) Assets extraction with path-traversal protection.
            if let Some(assets) = payload.get("assets") {
                let extracted = zip_bundle::restore_handoff_assets(assets, &std::env::temp_dir());
                asset_mapping = extracted.mapping;
                assets_restored = extracted.restored;
                assets_skipped = extracted.skipped;
                assets_bytes = extracted.bytes;
            }

            // 3c) Prepare imported chat history rows (task-stamp stripping and asset path rewriting).
            // The actual merge write goes through `app.native_chat.append_imported_messages`
            // after this blocking step so it shares the single-writer lock, legacy-format
            // reader, retention budget, index, and live-session snapshot boundary.
            let raw_messages = payload
                .get("messages")
                .and_then(Value::as_array)
                .or_else(|| {
                    payload
                        .get("context")
                        .and_then(|c| c.get("messages"))
                        .and_then(Value::as_array)
                })
                .cloned()
                .unwrap_or_default();
            if !raw_messages.is_empty() {
                let has_mapping = asset_mapping.as_array().is_some_and(|a| !a.is_empty());
                for msg in raw_messages {
                    if msg.is_object() {
                        let mut clean = zip_bundle::strip_source_task_stamps(&msg, merge_mode);
                        if has_mapping {
                            if let Some(content) = clean.get("content").and_then(Value::as_str) {
                                let rewritten =
                                    multicc_core::handoff_env::rewrite(content, &asset_mapping);
                                clean["content"] = Value::String(rewritten);
                            }
                        }
                        pending_history_rows.push(js::from_serde(&clean));
                    }
                }
            }

            // 3d) Git bundle replay (clean worktree + same repository check).
            let outcome = if let Some(bundle_bytes) = git_bundle_bytes.as_deref() {
                let src_branch = meta["branch"].as_str().filter(|s| !s.is_empty());
                let src_remote = payload
                    .get("contextDeps")
                    .and_then(|c| c.get("repoRemote"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                match target_worktree_path.as_deref() {
                    Some(wt) => zip_bundle::restore_git_bundle(
                        wt,
                        bundle_bytes,
                        src_branch,
                        src_remote,
                        target_dir_path.as_deref(),
                    ),
                    None => zip_bundle::GitRestoreOutcome {
                        restored: false,
                        git_ref: None,
                        git_branch: None,
                        note: Some(
                            "target session has no worktree/branch — the code layer was not applied"
                                .to_owned(),
                        ),
                    },
                }
            } else {
                let note = payload
                    .get("gitBundleNote")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        payload
                            .get("gitBundleZip")
                            .and_then(|g| g.get("note"))
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("no git payload in bundle")
                    .to_owned();
                zip_bundle::GitRestoreOutcome {
                    restored: false,
                    git_ref: None,
                    git_branch: None,
                    note: Some(note),
                }
            };

            // 3e) Generate HANDOFF.md inside the session memory folder.
            if let Some(target_dir) = session_mem_dir.as_deref() {
                let mut doc_payload = payload.clone();
                if doc_payload.get("sessionMeta").is_none() {
                    doc_payload["sessionMeta"] = meta.clone();
                }
                let doc = multicc_core::handoff_env::render(&json!({
                    "payload": doc_payload,
                    "memoryReport": memory_scopes_report,
                    "skillResults": skill_results,
                    "assetMapping": asset_mapping,
                    "gitNote": outcome.note,
                }));
                let _ = std::fs::create_dir_all(target_dir);
                let _ = multicc_core::state_file::write_text_atomic(
                    &target_dir.join("HANDOFF.md"),
                    &doc,
                    0o600,
                    0o700,
                );
            }

            outcome
        } else {
            zip_bundle::GitRestoreOutcome {
                restored: false,
                git_ref: None,
                git_branch: None,
                note: Some("environment-only import — the code layer was not applied".to_owned()),
            }
        };

        Ok((
            pending_history_rows,
            written_session_files,
            memory_scopes_report,
            skill_results,
            assets_restored,
            assets_skipped,
            assets_bytes,
            git_outcome,
        ))
    })
    .await?;

    let messages_restored = match (session_id.as_deref(), pending_history_rows.is_empty()) {
        (Some(sid), false) => app
            .native_chat
            .append_imported_messages(&app.data_root, sid, pending_history_rows)
            .await
            .map_err(|error| fail(500, &error))?,
        _ => 0,
    };

    let memory_files_restored = written_memory_files.len();
    let mut restored_obj = json!({
        "messages": messages_restored,
        "memoryFiles": memory_files_restored,
        "memoryScopes": memory_scopes_report,
        "skills": skill_results,
        "assets": {
            "restored": assets_restored,
            "skipped": assets_skipped,
            "bytes": assets_bytes,
        },
        "gitRestored": git_outcome.restored,
        "gitNote": git_outcome.note,
    });
    if let Some(ref git_ref) = git_outcome.git_ref {
        restored_obj["gitRef"] = json!(git_ref);
    }
    if let Some(ref git_branch) = git_outcome.git_branch {
        restored_obj["gitBranch"] = json!(git_branch);
    }

    let mut response = json!({
        "ok": true,
        "mode": mode,
        "sessionId": session_id,
        "messagesRestored": messages_restored,
        "memoryFilesRestored": memory_files_restored,
        "gitRestored": git_outcome.restored,
        "restored": restored_obj,
    });
    if let Some(ref git_ref) = git_outcome.git_ref {
        response["gitRef"] = json!(git_ref);
    }
    if let Some(ref git_branch) = git_outcome.git_branch {
        response["gitBranch"] = json!(git_branch);
    }
    if let Some(mut session) = target_record {
        if let Some(map) = session.as_object_mut() {
            map.remove("creationRequestHash");
        }
        response["session"] = session;
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_bundle_memory_name_rejects_traversal_and_hidden_files() {
        assert!(safe_bundle_memory_name("notes.md"));
        assert!(safe_bundle_memory_name("summary_2026-12.txt"));
        assert!(!safe_bundle_memory_name(""));
        assert!(!safe_bundle_memory_name(".hidden"));
        assert!(!safe_bundle_memory_name("../escape.md"));
        assert!(!safe_bundle_memory_name("sub/dir.md"));
        assert!(!safe_bundle_memory_name("sub\\dir.md"));
        assert!(!safe_bundle_memory_name("bad\0name"));
        assert!(!safe_bundle_memory_name(&"a".repeat(129)));
        for name in ["NUL.md", "name.", "notes:stream", "report?.md"] {
            assert_eq!(safe_bundle_memory_name(name), !cfg!(windows));
        }
    }
}
