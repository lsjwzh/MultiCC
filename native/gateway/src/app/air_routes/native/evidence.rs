use super::{creation, detail, shared, text, App, Inputs, Result};
use crate::app::directory_list;
use multicc_core::{code_revision, task_store::TaskStore};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

pub(super) async fn reconcile(app: &Arc<App>, request: Value) -> Result<Value> {
    let owner = app.clone();
    let (session, directories, journals) = tokio::task::spawn_blocking(move || {
        let mut store = shared::store(&owner.data_root)?;
        let mut inputs = Inputs::load(&owner, &mut store)?;
        let id = text(&request["taskId"]);
        if creation::bind(&owner, &mut store, &inputs, id)?.is_some() {
            inputs = Inputs::load(&owner, &mut store)?;
        }
        let entry = detail(
            &mut store,
            &inputs,
            &json!({"op":"task-open","taskId":id,"visit":false}),
        )?;
        let session = text(&entry["sessionId"]).to_owned();
        let rows = shared::store_call(&mut store, json!({"op":"list","kind":"delivery:merge"}))?;
        let journals = rows
            .as_array()
            .into_iter()
            .flatten()
            .filter(|row| {
                !session.is_empty() && row["sessionId"] == session && row["state"] == "prepared"
            })
            .cloned()
            .collect::<Vec<_>>();
        Ok::<_, super::Failure>((session, inputs.directories, journals))
    })
    .await
    .map_err(|error| error.to_string())??;
    let mut publications = Vec::with_capacity(journals.len());
    for entry in journals {
        let id = entry["id"].clone();
        let state = match recover(app, &session, &directories, entry).await? {
            true => "published",
            false => "unverified",
        };
        publications.push(json!({"operationId":id,"state":state}));
    }
    Ok(json!(publications))
}

async fn recover(app: &App, session: &str, directories: &[Value], entry: Value) -> Result<bool> {
    let path = Path::new(text(&entry["dirPath"]));
    let base = text(&entry["baseRef"]);
    let expected = text(&entry["integrationHead"]);
    if !path.is_absolute()
        || base.is_empty()
        || expected.is_empty()
        || text(&entry["id"]).is_empty()
    {
        return Ok(false);
    }
    let Ok(repo) = tokio::fs::canonicalize(path).await else {
        return Ok(false);
    };
    let mut registered = false;
    for dir in directories {
        if tokio::fs::canonicalize(text(&dir["path"]))
            .await
            .is_ok_and(|path| path == repo)
        {
            registered = true;
            break;
        }
    }
    if !registered {
        return Ok(false);
    }
    let lock = directory_list::repo_lock(&repo).await;
    let _permit = lock.lock().await;
    let reference = format!("{base}^{{commit}}");
    let ref_args = ["rev-parse", "--verify", "--end-of-options", &reference];
    if directory_list::git(&repo, &ref_args).await.as_deref() != Some(expected) {
        return Ok(false);
    }
    let observed_repo = repo.clone();
    let observed = tokio::task::spawn_blocking(move || {
        code_revision::observe_revision(
            &observed_repo,
            code_revision::DEFAULT_MAX_BYTES,
            code_revision::DEFAULT_MAX_FILES,
            0,
        )
    })
    .await
    .map_err(|error| error.to_string())?;
    let Ok(observed) = observed else {
        return Ok(false);
    };
    if observed.dirty
        || observed.head != expected
        || (entry["repoId"].as_str().is_some_and(|id| !id.is_empty())
            && entry["repoId"] != observed.repo_id)
        || directory_list::git(&repo, &ref_args).await.as_deref() != Some(expected)
    {
        return Ok(false);
    }

    let root = app.data_root.clone();
    let session = session.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut store = shared::store(&root)?;
        creation::transaction(&mut store, |store| {
            let id = text(&entry["id"]);
            let current = creation::get(store, "delivery:merge", id)?;
            if current != entry {
                return Ok(current["state"] == "published" && current["sessionId"] == session);
            }
            let mut published = entry.clone();
            published["repoId"] = json!(observed.repo_id);
            published["publishedRevision"] = json!(observed.revision);
            published["publishedAt"] = json!(shared::now());
            published["state"] = json!("published");
            creation::set(store, "delivery:merge", id, &published)?;
            correlate(store, &session)?;
            Ok(true)
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn correlate(store: &mut TaskStore, session: &str) -> Result<()> {
    let latest = creation::get(store, "delivery:latest", session)?;
    let run = creation::get(store, "task-first:run-result", text(&latest["runId"]))?;
    if run["sessionId"] != session {
        return Ok(());
    }
    let journal = store.delivery_latest_published_merge(&json!({"sessionId":session,
        "repoId":run["repoId"],"baseRef":run["baseRef"],"endCodeRevision":run["endCodeRevision"]}))?;
    if journal.is_null() {
        return Ok(());
    }
    for (record, fields) in [
        (&journal, &["id", "sourceHead", "integrationHead"][..]),
        (&run, &["id", "attemptId", "workspaceId", "baseRef"][..]),
    ] {
        if fields.iter().any(|field| record.get(*field).is_none()) {
            return Err("invalid_record_value".to_owned().into());
        }
    }
    let id = format!(
        "integration_{}",
        creation::hash(&json!([run["id"], run["attemptId"], journal["id"]]))
    );
    let integration = json!({"id":id,"operationId":journal["id"],"runId":run["id"],
        "attemptId":run["attemptId"],"workspaceId":run["workspaceId"],"repoId":run["repoId"],
        "coveredCodeRevision":run["endCodeRevision"],"sourceHead":journal["sourceHead"],
        "integrationHead":journal["integrationHead"],"baseRef":run["baseRef"],
        "outcome":"integrated","verified":true,"revoked":false});
    let prior = creation::get(store, "task-first:integration", &id)?;
    if prior.is_null() {
        creation::set(store, "task-first:integration", &id, &integration)?;
    } else if prior != integration {
        return Err("immutable_fact_conflict".to_owned().into());
    }
    Ok(())
}
