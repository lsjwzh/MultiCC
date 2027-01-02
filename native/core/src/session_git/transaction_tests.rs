use super::*;

struct Fixture {
    root: PathBuf,
    checkout: Checkout,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn commit(path: &Path, name: &str, content: &str, title: &str) -> String {
    fs::write(path.join(name), content).await.unwrap();
    read(path, &["add", "-f", "--", name]).await.unwrap();
    read(path, &["commit", "-m", title]).await.unwrap();
    read(path, &["rev-parse", "HEAD"]).await.unwrap()
}

impl Fixture {
    async fn new() -> Self {
        let root = std::env::temp_dir().join(random_id::prefixed_id("merge-test").unwrap());
        let repo = root.join("repo");
        let tree = root.join("session");
        fs::create_dir_all(&repo).await.unwrap();
        read(&repo, &["init", "-b", "main"]).await.unwrap();
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
            ("core.autocrlf", "false"),
        ] {
            read(&repo, &["config", key, value]).await.unwrap();
        }
        commit(&repo, ".gitignore", "private.txt\n", "initial").await;
        read(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "multicc/task",
                "../session",
                "main",
            ],
        )
        .await
        .unwrap();
        let checkout = Checkout::open(&repo, &tree, "main", "multicc/task")
            .await
            .unwrap();
        Self { root, checkout }
    }
}

async fn head(path: &Path) -> String {
    read(path, &["rev-parse", "HEAD"]).await.unwrap()
}

#[tokio::test]
async fn auto_commit_keeps_temp_output_and_user_data_out_of_git() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    for (name, content) in [
        ("src/lib.rs", "pub fn f() {}"),
        ("assets/logo.png", "png"),
        ("tmp/out.txt", "scratch"),
        ("debug.log", "log"),
        (".env", "TOKEN=secret"),
        ("Screenshot 1.png", "png"),
        ("data/users.sqlite", "db"),
    ] {
        let file = c.tree.join(name);
        fs::create_dir_all(file.parent().unwrap()).await.unwrap();
        fs::write(file, content).await.unwrap();
    }
    // Runtime data dropped in the main checkout must not block the merge.
    fs::write(c.repo.join("notes.log"), "user data")
        .await
        .unwrap();

    let result = c.merge().await.unwrap();
    assert_eq!(result["committed"], true, "{result}");
    assert_eq!(result["merged"], true, "{result}");
    assert_eq!(result["excluded"]["count"], 6, "{result}");
    let files = read(&c.repo, &["ls-tree", "-r", "--name-only", "HEAD"])
        .await
        .unwrap();
    let files: Vec<&str> = files.lines().collect();
    assert_eq!(files, vec![".gitignore", "assets/logo.png", "src/lib.rs"]);
    // Files stay on disk, are ignored from now on, and both sides are clean.
    assert!(fs::try_exists(c.tree.join(".env")).await.unwrap());
    assert_eq!(status(&c.tree).await.unwrap(), "");
    assert_eq!(status(&c.repo).await.unwrap(), "");
    let exclude = fs::read_to_string(c.repo.join(".git/info/exclude"))
        .await
        .unwrap();
    assert!(exclude.contains("\n/tmp/\n"), "{exclude}");
    assert!(exclude.contains("\n/notes.log\n"), "{exclude}");
    let again = c.merge().await.unwrap();
    assert_eq!(again["merged"], false);
    assert!(again.get("excluded").is_none());
}

#[tokio::test]
async fn base_with_untracked_source_is_still_blocked() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    fs::write(c.repo.join("wip.rs"), "fn main() {}")
        .await
        .unwrap();
    fs::write(c.tree.join("feature.rs"), "fn f() {}")
        .await
        .unwrap();
    let result = c.merge().await.unwrap();
    assert_eq!(result["blocked"], true, "{result}");
    assert_eq!(result["reasons"], json!(["base-dirty"]));
}

#[tokio::test]
async fn auto_commit_fast_forwards_without_wrapping_the_new_commit() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let base = head(&c.repo).await;
    fs::write(c.tree.join("feature"), "new").await.unwrap();
    let result = c.merge().await.unwrap();
    assert_eq!(result["committed"], true);
    assert_eq!(result["merged"], true);
    assert_eq!(head(&c.repo).await, head(&c.tree).await);
    assert_eq!(
        read(&c.repo, &["show", "-s", "--format=%P"]).await.unwrap(),
        base
    );
    assert_eq!(c.merge().await.unwrap()["merged"], false);
}

#[tokio::test]
async fn fetched_same_tree_tip_is_published_verbatim() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    read(
        &c.tree,
        &["commit", "--allow-empty", "-m", "upstream history"],
    )
    .await
    .unwrap();
    let tip = head(&c.tree).await;
    read(&c.repo, &["update-ref", "refs/remotes/origin/main", &tip])
        .await
        .unwrap();
    let result = c.merge().await.unwrap();
    assert_eq!(result["syncedBack"], true);
    assert_eq!(head(&c.repo).await, tip);
    assert_eq!(c.merge().await.unwrap()["merged"], false);
}

#[tokio::test]
async fn fast_forward_protects_ignored_files_on_the_base() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let base = head(&c.repo).await;
    let private = c.repo.join("private.txt");
    fs::write(&private, "local only").await.unwrap();
    let source = commit(&c.tree, "private.txt", "tracked", "add file").await;
    assert!(c.merge().await.is_err());
    assert_eq!(fs::read_to_string(private).await.unwrap(), "local only");
    assert_eq!(head(&c.repo).await, base);
    assert_eq!(head(&c.tree).await, source);
}

#[tokio::test]
async fn equivalent_local_tips_align_without_an_empty_merge() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(&c.tree, "feature", "same", "original").await;
    let base = commit(&c.repo, "feature", "same", "replay").await;
    assert_ne!(source, base);
    let result = c.merge().await.unwrap();
    assert_eq!(result["merged"], false);
    assert_eq!(result["syncedBack"], true);
    assert_eq!(head(&c.repo).await, base);
    assert_eq!(head(&c.tree).await, base);
    assert_eq!(c.merge().await.unwrap()["merged"], false);
}

#[tokio::test]
async fn replayed_change_with_extra_base_files_syncs_once_and_keeps_backup() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(&c.tree, "feature", "same", "original").await;
    commit(&c.repo, "feature", "same", "replayed elsewhere").await;
    let base = commit(&c.repo, "extra", "only on main", "other work").await;
    let result = c.merge().await.unwrap();
    assert_eq!(result["merged"], false);
    assert_eq!(result["syncedBack"], true);
    let backup = result["backup"]["ref"].as_str().unwrap();
    assert_eq!(read(&c.repo, &["rev-parse", backup]).await.unwrap(), source);
    assert_eq!(head(&c.tree).await, base);
    assert_eq!(
        fs::read_to_string(c.tree.join("extra")).await.unwrap(),
        "only on main"
    );
    assert_eq!(c.merge().await.unwrap()["merged"], false);
    assert_eq!(head(&c.repo).await, base);
}

#[tokio::test]
async fn divergent_published_history_is_not_rewritten_or_wrapped() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(&c.tree, "feature", "same", "remote").await;
    let base = commit(&c.repo, "feature", "same", "local").await;
    read(
        &c.repo,
        &["update-ref", "refs/remotes/origin/main", &source],
    )
    .await
    .unwrap();
    for _ in 0..2 {
        let result = c.merge().await.unwrap();
        assert_eq!(result["reason"], "remote-history");
        assert_eq!(result["syncedBack"], false);
        assert_eq!(head(&c.tree).await, source);
        assert_eq!(head(&c.repo).await, base);
    }
}

#[tokio::test]
async fn real_merge_preserves_both_parents_and_normalizes_the_subject() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(
        &c.tree,
        "feature",
        "one",
        "chore(merge): chore(merge): topic",
    )
    .await;
    let base = commit(&c.repo, "other", "two", "main change").await;
    let result = c.merge().await.unwrap();
    assert_eq!(result["merged"], true);
    assert_eq!(head(&c.tree).await, head(&c.repo).await);
    let log = read(&c.repo, &["show", "-s", "--format=%P%n%s"])
        .await
        .unwrap();
    assert_eq!(log, format!("{base} {source}\nchore(merge): topic"));
    assert_eq!(c.merge().await.unwrap()["merged"], false);
}

#[tokio::test]
async fn conflict_stays_in_the_disposable_checkout() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(&c.tree, "feature", "one", "work").await;
    let base = commit(&c.repo, "feature", "two", "other").await;
    let result = c.merge().await.unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["conflicts"], json!(["feature"]));
    assert_eq!(head(&c.tree).await, source);
    assert_eq!(head(&c.repo).await, base);
    assert!(status(&c.repo).await.unwrap().is_empty());
    assert!(status(&c.tree).await.unwrap().is_empty());
}

#[tokio::test]
async fn equivalent_sync_does_not_overwrite_ignored_files() {
    let f = Fixture::new().await;
    let c = &f.checkout;
    let source = commit(&c.tree, "feature", "same", "work").await;
    commit(&c.repo, "feature", "same", "replay").await;
    let base = commit(&c.repo, "private.txt", "from main", "extra").await;
    let private = c.tree.join("private.txt");
    fs::write(&private, "local only").await.unwrap();
    assert!(c.merge().await.is_err());
    assert_eq!(fs::read_to_string(private).await.unwrap(), "local only");
    assert_eq!(head(&c.tree).await, source);
    assert_eq!(head(&c.repo).await, base);
}
