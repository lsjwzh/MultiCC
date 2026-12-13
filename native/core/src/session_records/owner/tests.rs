use super::*;

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let name = crate::random_id::prefixed_id("multicc-records").unwrap();
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn row(id: &str, directory: &str) -> V {
    V::object(vec![
        ("id", id.into()),
        ("dirId", directory.into()),
        ("kind", "chat".into()),
    ])
}

#[test]
fn snapshots_share_untouched_rows_and_isolate_edits_and_order() {
    let mut original = RecordTable::default();
    original.insert(row("a", "old")).unwrap();
    original.insert(row("b", "old")).unwrap();
    let a = JsString::from("a");
    let b = JsString::from("b");
    let mut draft = original.clone();
    assert!(Arc::ptr_eq(&original.0, &draft.0));
    *draft.get_mut(&a).unwrap() = row("a", "new");
    assert_eq!(original.get(&a), Some(&row("a", "old")));
    assert!(std::ptr::eq(
        original.get(&b).unwrap(),
        draft.get(&b).unwrap()
    ));
    assert!(!original.same_ordered_rows(&draft));
    assert_eq!(
        draft.insert(row("a", "old")).unwrap(),
        Some(row("a", "new"))
    );
    assert!(original.same_ordered_rows(&draft));
    let removed = draft.remove(&a).unwrap();
    draft.insert(removed).unwrap();
    assert!(!original.same_ordered_rows(&draft));
    let (serialized, restored) = draft.prepare().unwrap();
    assert!(draft.same_ordered_rows(&restored));
    assert_eq!(
        serialized,
        js::json_stringify(&V::Array(vec![row("b", "old"), row("a", "old")])).unwrap()
    );
}

#[test]
fn automation_positions_follow_edits_and_removals_without_changing_snapshots() {
    let mut table = RecordTable::default();
    let a = JsString::from("a");
    let b = JsString::from("b");
    table.insert(row("a", "dir")).unwrap();
    table.insert(row("b", "dir")).unwrap();
    assert_eq!(table.automation_candidates().count(), 0);
    let snapshot = table.clone();
    *table.get_mut(&b).unwrap() = js::json_parse(r#"{"id":"b","triggers":[{}]}"#).unwrap();
    assert_eq!(snapshot.automation_candidates().count(), 0);
    assert_eq!(table.automation_candidates().next(), table.get(&b));
    table.remove(&a);
    assert_eq!(table.automation_candidates().next(), table.get(&b));
    table
        .insert(js::json_parse(r#"{"id":"b","triggers":[]}"#).unwrap())
        .unwrap();
    assert_eq!(table.automation_candidates().count(), 0);
    *table.get_mut(&b).unwrap() =
        js::json_parse(r#"{"id":"b","unattended":{"status":"active"}}"#).unwrap();
    assert_eq!(table.automation_candidates().next(), table.get(&b));
}

#[tokio::test]
async fn idle_readers_wake_on_every_publication_even_before_first_poll() {
    use tokio::time::{timeout, Duration};
    let root = Root::new();
    let records = SessionRecords::open(&root.0).unwrap();
    let limit = Duration::from_secs(1);
    let trigger = records.changed();
    let supervisor = records.changed();
    assert_eq!(
        records
            .snapshot()
            .unwrap()
            .sessions
            .automation_candidates()
            .count(),
        0
    );
    assert!(records.no_session_triggers() && records.no_supervised_sessions());
    records
        .stage(|table| table.insert(js::json_parse(r#"{"id":"s","triggers":[{}]}"#).unwrap()))
        .unwrap();
    timeout(limit, trigger).await.unwrap();
    timeout(limit, supervisor).await.unwrap();
    assert!(!records.no_session_triggers());
    let flushed = records.changed();
    records.flush("test").unwrap();
    timeout(limit, flushed).await.unwrap();
    let updated = records.changed();
    let (_, saved) = records
        .best_effort("test", |table| Ok(table.remove(&"s".into())))
        .unwrap();
    saved.unwrap();
    timeout(limit, updated).await.unwrap();
    let recovered = records.changed();
    records.recover().unwrap();
    timeout(limit, recovered).await.unwrap();
}

#[test]
fn background_and_directory_projections_follow_the_visible_revision() {
    let root = Root::new();
    let records = SessionRecords::open(&root.0).unwrap();
    assert!(!records.no_session_triggers());
    let old = records.snapshot().unwrap().sessions;
    let revision = old.revision();
    assert_eq!(old.processing_candidates().count(), 0);
    assert!(records.no_supervised_sessions() && records.no_session_triggers());
    let item = js::json_parse(r#"{"id":"s","dirId":"d","cli":"codex","kind":"chat","unattended":{"status":"active"},"processing":true,"retiredWorktrees":[{}]}"#).unwrap();
    records.stage(|table| table.insert(item)).unwrap();
    let visible = records.snapshot().unwrap().sessions;
    assert!(!revision.matches(&visible));
    assert_eq!(visible.worktree_candidates().count(), 1);
    assert_eq!(visible.processing_candidates().count(), 1);
    assert!(!records.no_supervised_sessions());
    assert!(records.no_session_triggers());
    assert_eq!(old.directory_counts("d")["codex_chat"], 0);
    assert_eq!(visible.directory_counts("d")["codex_chat"], 1);
    let mut copy = visible.clone();
    copy.remove(&"s".into());
    assert_eq!(copy.directory_counts("d")["codex_chat"], 0);
    assert_eq!(visible.directory_counts("d")["codex_chat"], 1);
    let before = copy.revision();
    copy.insert(row("b", "d")).unwrap();
    assert!(!before.matches(&copy));
}

#[test]
fn replays_torn_legacy_directory_delete_before_publishing_tables() {
    let root = Root::new();
    let paths = Paths::new(root.0.clone());
    paths
        .directories
        .save(&V::Array(vec![V::object(vec![("id", "dir".into())])]))
        .unwrap();
    paths
        .sessions
        .save(&V::Array(vec![row("old", "dir")]))
        .unwrap();
    let entry = JournalEntry {
        id: "legacy-delete".into(),
        kind: "delete-directory".into(),
        ts: "1".into(),
        files: vec![
            journal_file(&paths.directories, "[]".into()),
            journal_file(&paths.sessions, "[]".into()),
        ],
    };
    let journal = state_tx::write_journal(&paths.journal, &entry).unwrap();
    state_tx::apply_file(&entry.files[0]).unwrap();

    let owner = SessionRecords::open(&root.0).unwrap();
    assert_eq!(owner.boot_report().journal.replayed, 1);
    assert!(!journal.exists());
    assert!(owner
        .read(|tables| tables.sessions.is_empty() && tables.directories.is_empty())
        .unwrap());
    let previous = fs::read_to_string(paths.root.join("directories.json.bak1")).unwrap();
    assert!(previous.contains("\"id\": \"dir\""));
    assert!(!paths.root.join("directories.json.bak2").exists());
}

#[test]
fn backup_recovery_preserves_the_last_good_generation() {
    let root = Root::new();
    let paths = Paths::new(root.0.clone());
    paths
        .sessions
        .save(&V::Array(vec![row("first", "dir")]))
        .unwrap();
    paths
        .sessions
        .save(&V::Array(vec![row("second", "dir")]))
        .unwrap();
    fs::write(&paths.sessions.file, b"{damaged").unwrap();

    let owner = SessionRecords::open(&root.0).unwrap();
    let backup = root.0.join("sessions.json.bak1");
    assert_eq!(
        owner.boot_report().sessions_recovered_from.as_ref(),
        Some(&backup)
    );
    assert_eq!(
        fs::read(&paths.sessions.file).unwrap(),
        fs::read(backup).unwrap()
    );
    assert!(owner
        .read(|tables| tables.sessions.get(&"first".into()).is_some())
        .unwrap());
}

#[test]
fn failed_mutation_preserves_earlier_staged_task_state_until_flush() {
    let root = Root::new();
    let id = JsString::from("session");
    let owner = SessionRecords::open(&root.0).unwrap();
    assert!(SessionRecords::open(&root.0).is_err());
    owner
        .mutate("create", |tables| {
            tables.sessions.insert(row("session", "dir"))
        })
        .unwrap();
    let patch = V::object(vec![("classifyState", "A".into())]);
    owner
        .stage(|table| table.patch_task_state(&id, &patch, 42.0))
        .unwrap();
    assert!(owner.is_dirty().unwrap());
    assert_eq!(
        owner.transact("delete", |tables| {
            tables.sessions.remove(&id);
            Err::<(), _>("aborted".into())
        }),
        Err(MutationError::Rejected("aborted".into()))
    );
    assert!(owner.is_dirty().unwrap());
    owner.flush("task-state").unwrap();
    assert!(!owner.is_dirty().unwrap());
    drop(owner);

    let reopened = SessionRecords::open(&root.0).unwrap();
    let task_state = reopened
        .read(|tables| tables.sessions.task_state(&id))
        .unwrap()
        .unwrap();
    assert_eq!(task_state.get("classifyState"), Some(&"A".into()));
    assert_eq!(task_state.get("classifyUpdatedAt"), Some(&V::Number(42.0)));
}

#[test]
fn out_of_band_write_requires_recovery_and_keeps_snapshots_detached() {
    let root = Root::new();
    let paths = Paths::new(root.0.clone());
    let local = JsString::from("local");
    paths
        .sessions
        .save(&V::Array(vec![row("local", "dir")]))
        .unwrap();
    let owner = SessionRecords::open(&root.0).unwrap();
    let before = owner.snapshot().unwrap();
    paths
        .sessions
        .save(&V::Array(vec![row("external", "dir")]))
        .unwrap();

    assert!(matches!(
        owner.transact("remove", |tables| Ok(tables.sessions.remove(&local))),
        Err(MutationError::RefreshRequired(_))
    ));
    assert!(matches!(
        owner.transact::<()>("remove", |_| panic!("must recover first")),
        Err(MutationError::RecoveryRequired)
    ));
    owner.recover().unwrap();
    assert!(before.sessions.get(&local).is_some());
    assert_eq!(owner.session(&local).unwrap(), None);
    assert_eq!(
        owner.session(&"external".into()).unwrap(),
        Some(row("external", "dir"))
    );
}
