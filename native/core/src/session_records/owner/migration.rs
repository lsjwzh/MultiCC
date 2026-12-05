use super::{journal_file, persist, put, Paths, RecordTable, V};
use crate::{chat_history_file, chat_history_index_db, cli_capability, js, random_id, state_file};
use std::{fs, path::Path};

pub(super) fn is_aux(row: &V) -> bool {
    is_string(row.get("id"), "__aux__") || is_string(row.get("type"), "aux")
}

fn is_string(value: Option<&V>, expected: &str) -> bool {
    matches!(value, Some(V::String(text)) if text == expected)
}

fn has_schema(row: &V) -> bool {
    ["dirId", "kind"]
        .iter()
        .any(|key| !matches!(row.get(key), None | Some(V::Undefined)))
}

pub(super) fn migrate(
    paths: &Paths,
    directories: &mut RecordTable,
    sessions: &mut RecordTable,
) -> Result<bool, String> {
    let flat = sessions.values().any(|row| !is_aux(row)) && !sessions.values().any(has_schema);
    if flat {
        let history = paths.root.join("chat_history");
        let mut converted = RecordTable::default();
        for row in sessions.values() {
            if is_aux(row) {
                converted.insert(row.clone())?;
                continue;
            }
            let dir_id = random_id::random_uuid_v4()
                .map_err(|_| "STATE_MIGRATION_FAILED: entropy unavailable")?;
            let field = |name| row.get(name).cloned().unwrap_or(V::Undefined);
            directories.insert(V::object(vec![
                ("id", V::from(dir_id.as_str())),
                ("name", field("id")),
                ("path", field("cwd")),
                ("createdAt", field("createdAt")),
            ]))?;
            let terminal_id = field("claudeSessionId");
            converted.insert(V::object(vec![
                ("id", field("id")),
                ("dirId", V::from(dir_id.as_str())),
                ("cli", V::from("claude")),
                ("kind", V::from("terminal")),
                (
                    "cliSessionId",
                    if js::truthy(&terminal_id) {
                        terminal_id
                    } else {
                        V::Null
                    },
                ),
                ("createdAt", field("createdAt")),
            ]))?;
            let chat_id = field("chatClaudeSessionId");
            if js::truthy(&chat_id) {
                let old_id = js::js_to_string(&field("id"));
                let mut new_id = old_id.clone();
                new_id.push_str("-chat");
                rename_history(&history, &old_id, &new_id)?;
                converted.insert(V::object(vec![
                    ("id", V::String(new_id)),
                    ("dirId", V::from(dir_id.as_str())),
                    ("cli", V::from("claude")),
                    ("kind", V::from("chat")),
                    ("cliSessionId", chat_id),
                    ("createdAt", field("createdAt")),
                ]))?;
            }
        }
        *sessions = converted;
        let raw = fs::read(&paths.sessions.file)
            .map_err(|error| format!("STATE_MIGRATION_FAILED: {error}"))?;
        state_file::write_bytes_atomic(
            &paths.root.join("sessions.json.pre-directory.bak"),
            &raw,
            state_file::FILE_MODE,
            state_file::DIR_MODE,
        )
        .map_err(|error| format!("STATE_MIGRATION_FAILED: {error}"))?;
    }

    let mut changed = false;
    for record in sessions.0.values_mut() {
        changed |= normalize_claude(record);
        changed |= normalize_lane_aliases(record);
    }
    if flat || changed {
        let mut files = Vec::new();
        if flat {
            let (payload, canonical_dirs) = directories.prepare()?;
            files.push(journal_file(&paths.directories, payload));
            *directories = canonical_dirs;
        }
        let (payload, canonical_sessions) = sessions.prepare()?;
        files.push(journal_file(&paths.sessions, payload));
        persist(paths, "startup.schema-migration", files).map_err(|failure| failure.message)?;
        *sessions = canonical_sessions;
    }
    Ok(flat || changed)
}

fn rename_history(root: &Path, from: &js::JsString, to: &js::JsString) -> Result<(), String> {
    let from = chat_history_file::safe_stem(from.as_units().iter().copied());
    let to = chat_history_file::safe_stem(to.as_units().iter().copied());
    let old = chat_history_file::transcript_path(root, &from);
    let new = chat_history_file::transcript_path(root, &to);
    let io_error = |error| format!("STATE_MIGRATION_FAILED: chat history: {error}");
    if !old.try_exists().map_err(io_error)? || new.try_exists().map_err(io_error)? {
        return Ok(());
    }
    let old_view = chat_history_file::visibility_path(root, &from);
    let new_view = chat_history_file::visibility_path(root, &to);
    let move_view = old_view.try_exists().map_err(io_error)?;
    if move_view {
        state_file::write_bytes_atomic(
            &new_view,
            &fs::read(&old_view).map_err(io_error)?,
            state_file::FILE_MODE,
            state_file::DIR_MODE,
        )
        .map_err(io_error)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&old, fs::Permissions::from_mode(state_file::FILE_MODE))
            .map_err(io_error)?;
    }
    fs::rename(&old, &new).map_err(io_error)?;
    state_file::sync_parent(&new).map_err(io_error)?;
    if move_view {
        fs::remove_file(&old_view).map_err(io_error)?;
        state_file::sync_parent(&old_view).map_err(io_error)?;
    }
    chat_history_index_db::rename_session(root, &from, &to);
    Ok(())
}

fn normalize_claude(record: &mut V) -> bool {
    let mut changed = false;
    if claude_lane(record.get("cli"), true) {
        changed |= normalize_workflow(record);
    }
    if claude_lane(record.get("cli"), false) {
        if let V::Object(fields) = record {
            if let Some(index) = fields
                .iter()
                .position(|(key, value)| key == "_streamSessionId" && js::truthy(value))
            {
                let (_, id) = fields.remove(index);
                put(fields, "cliSessionId", id);
                changed = true;
            }
        }
    }
    if let V::Object(fields) = record {
        if let Some((_, pending)) = fields
            .iter_mut()
            .find(|(key, _)| key == "pendingConfiguration")
        {
            if claude_lane(pending.get("cli"), true) {
                if let V::Object(pending) = pending {
                    if let Some((_, profile)) = pending.iter_mut().find(|(key, _)| key == "profile")
                    {
                        changed |= normalize_workflow(profile);
                    }
                }
            }
        }
        if let Some((_, V::Object(states))) = fields.iter_mut().find(|(key, _)| key == "cliStates")
        {
            for (lane, state) in states {
                if !matches!(lane.to_string_lossy().as_str(), "claude" | "claude-exp") {
                    continue;
                }
                changed |= normalize_workflow(state);
                if let Some(id) = state
                    .get("streamSessionId")
                    .filter(|value| js::truthy(value))
                    .cloned()
                {
                    if let V::Object(fields) = state {
                        put(fields, "cliSessionId", id);
                        put(fields, "streamSessionId", V::Null);
                        changed = true;
                    }
                }
            }
        }
    }
    changed
}

/// The live lane id a retired alias stands for (`claude-exp` -> `claude`,
/// `codex-exp` -> `codex`). Exact match only, like every persisted lane id.
fn live_lane(value: &V) -> Option<&'static str> {
    let V::String(text) = value else {
        return None;
    };
    let text = text.to_string_lossy();
    cli_capability::ALIASES
        .iter()
        .find(|(alias, _)| *alias == text)
        .map(|(_, live)| *live)
}

fn fold_lane(value: &mut V) -> bool {
    match live_lane(value) {
        Some(live) => {
            *value = V::from(live);
            true
        }
        None => false,
    }
}

/// Remembered per-lane state keyed by an alias moves under the live id. If
/// both spellings exist the alias entry wins: it was the promoted lane's
/// state, the live-id entry is the retired one-shot lane's.
fn fold_state_keys(states: &mut V) -> bool {
    let V::Object(fields) = states else {
        return false;
    };
    let mut changed = false;
    for (alias, live) in cli_capability::ALIASES {
        let Some(index) = fields.iter().position(|(key, _)| key == *alias) else {
            continue;
        };
        let (_, state) = fields.remove(index);
        put(fields, *live, state);
        changed = true;
    }
    changed
}

/// Older builds persisted the retired lane ids verbatim. Fold every persisted
/// lane reference into the live id once, so no later code compares spellings:
/// the record's own `cli`, its remembered per-lane states, a staged
/// configuration and the Auto pool candidates. Idempotent.
fn normalize_lane_aliases(record: &mut V) -> bool {
    let V::Object(fields) = record else {
        return false;
    };
    let mut changed = false;
    for (key, value) in fields.iter_mut() {
        if key == "cli" {
            changed |= fold_lane(value);
        } else if key == "cliStates" {
            changed |= fold_state_keys(value);
        } else if key == "pendingConfiguration" {
            if let V::Object(pending) = value {
                for (name, inner) in pending.iter_mut() {
                    if name == "cli" {
                        changed |= fold_lane(inner);
                    }
                }
            }
        } else if key == "providerSelection" {
            let V::Object(selection) = value else {
                continue;
            };
            for (name, inner) in selection.iter_mut() {
                let (true, V::Array(candidates)) = (name == "candidates", inner) else {
                    continue;
                };
                for candidate in candidates {
                    if let V::Object(candidate) = candidate {
                        for (name, inner) in candidate.iter_mut() {
                            if name == "cli" {
                                changed |= fold_lane(inner);
                            }
                        }
                    }
                }
            }
        }
    }
    changed
}

fn claude_lane(value: Option<&V>, include_default: bool) -> bool {
    is_string(value, "claude")
        || is_string(value, "claude-exp")
        || (include_default && value.is_none_or(V::is_nullish))
}

fn normalize_workflow(profile: &mut V) -> bool {
    if !is_string(profile.get("effort"), "ultracode") {
        return false;
    }
    let model = match profile.get("model") {
        Some(V::String(model)) => model.to_string_lossy(),
        _ => String::new(),
    };
    let V::Object(fields) = profile else {
        return false;
    };
    let effort = cli_capability::legacy_claude_effort(&model);
    put(fields, "effort", effort.map_or(V::Null, V::from));
    put(fields, "claudeWorkflow", V::Bool(true));
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(value: serde_json::Value) -> V {
        js::from_serde(&value)
    }

    #[test]
    fn retired_lane_aliases_fold_into_the_live_lane_everywhere_they_are_persisted() {
        let mut row = record(json!({
            "id": "s", "kind": "chat", "cli": "codex-exp", "cliSessionId": "thread-1",
            "cliStates": {
                "codex": {"cliSessionId": "retired-exec-thread"},
                "codex-exp": {"cliSessionId": "thread-1"},
                "claude-exp": {"cliSessionId": "claude-1"},
                "opencode": {"cliSessionId": "oc-1"},
            },
            "pendingConfiguration": {"cli": "claude-exp", "fresh": false},
            "providerSelection": {"mode": "auto", "candidates": [
                {"providerId": "a", "cli": "codex-exp"},
                {"providerId": "b", "cli": "opencode"},
                {"providerId": "c"},
            ]},
        }));
        assert!(normalize_lane_aliases(&mut row));
        let out = js::to_serde(&row);
        assert_eq!(out["cli"], "codex");
        assert_eq!(out["cliSessionId"], "thread-1");
        // The alias entry (the promoted lane) wins over the retired lane's.
        assert_eq!(out["cliStates"]["codex"]["cliSessionId"], "thread-1");
        assert!(out["cliStates"].get("codex-exp").is_none());
        assert_eq!(out["cliStates"]["claude"]["cliSessionId"], "claude-1");
        assert!(out["cliStates"].get("claude-exp").is_none());
        assert_eq!(out["cliStates"]["opencode"]["cliSessionId"], "oc-1");
        assert_eq!(out["pendingConfiguration"]["cli"], "claude");
        assert_eq!(out["providerSelection"]["candidates"][0]["cli"], "codex");
        assert_eq!(out["providerSelection"]["candidates"][1]["cli"], "opencode");
        assert!(out["providerSelection"]["candidates"][2]
            .get("cli")
            .is_none());
    }

    #[test]
    fn lane_alias_folding_is_idempotent_and_leaves_live_records_alone() {
        let live = json!({
            "id": "s", "cli": "codex", "cliStates": {"codex": {"cliSessionId": "t"}},
            "providerSelection": {"candidates": [{"providerId": "a", "cli": "claude"}]},
        });
        let mut row = record(live.clone());
        assert!(!normalize_lane_aliases(&mut row));
        assert_eq!(js::to_serde(&row), live);
        let mut aliased = record(json!({"cli": "claude-exp"}));
        assert!(normalize_lane_aliases(&mut aliased));
        assert!(!normalize_lane_aliases(&mut aliased));
        // Case and padding are not aliases: lane ids are exact everywhere else.
        let mut odd = record(json!({"cli": " CODEX-EXP "}));
        assert!(!normalize_lane_aliases(&mut odd));
    }
}
