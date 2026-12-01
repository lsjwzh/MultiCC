// SQL frozen from the v2 index contract. Business control flow lives in Rust.
pub(super) const MATCH_SQL: &str = r#"SELECT c.scope, c.ref_id AS refId, c.ord, c.item_id AS itemId, c.kind, c.dir_id AS dirId,
    c.task_id AS taskId, c.content_hash AS contentHash, c.text, c.updated_at AS updatedAt, bm25(search_fts) AS rank
  FROM search_fts JOIN search_chunk c ON c.id = search_fts.rowid
  WHERE search_fts MATCH ? AND c.scope = ?__FILTERS__
  ORDER BY rank ASC, c.updated_at DESC LIMIT ?"#;
pub(super) const LIKE_SQL: &str = r#"SELECT c.scope, c.ref_id AS refId, c.ord, c.item_id AS itemId, c.kind, c.dir_id AS dirId,
    c.task_id AS taskId, c.content_hash AS contentHash, c.text, c.updated_at AS updatedAt
  FROM search_chunk c
  WHERE c.scope = ? AND c.text LIKE ? ESCAPE '\'__FILTERS__
  ORDER BY c.updated_at DESC LIMIT ?"#;

pub(super) const PREPARED: &[&str] = &[
    r#"SELECT id, content_hash, task_id, dir_id FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord = ?"#,
    r#"INSERT INTO search_chunk (scope, ref_id, ord, item_id, kind, dir_id, task_id, text, content_hash, updated_at, source_mtime) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id"#,
    r#"UPDATE search_chunk SET item_id = ?, kind = ?, dir_id = ?, task_id = ?, text = ?, content_hash = ?, updated_at = ?, source_mtime = ? WHERE id = ?"#,
    r#"UPDATE search_chunk SET task_id = ?, dir_id = ? WHERE id = ?"#,
    r#"INSERT OR REPLACE INTO search_fts(rowid, tokens) VALUES (?, ?)"#,
    r#"DELETE FROM search_fts WHERE rowid = ?"#,
    r#"DELETE FROM search_chunk WHERE id = ?"#,
    r#"SELECT value FROM search_meta WHERE key = ?"#,
    r#"INSERT OR REPLACE INTO search_meta(key, value) VALUES (?, ?)"#,
    r#"DELETE FROM search_meta WHERE key = ? RETURNING key"#,
    r#"SELECT count(*) AS n FROM search_meta WHERE substr(key, 1, ?) = ?"#,
    r#"SELECT key FROM search_meta WHERE substr(key, 1, ?) = ? ORDER BY key"#,
    r#"SELECT id FROM search_chunk WHERE scope = ? AND ref_id = ?"#,
    r#"SELECT id FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord > ?"#,
    r#"SELECT content_hash AS hash FROM search_chunk WHERE scope = ? AND ref_id = ? AND ord < ?"#,
    r#"SELECT ref_id AS refId, count(*) AS chunks, max(source_mtime) AS updatedAt, max(dir_id) AS dirId FROM search_chunk WHERE scope = ? GROUP BY ref_id ORDER BY ref_id"#,
    r#"SELECT scope, count(*) AS chunks, count(DISTINCT ref_id) AS refs, sum(length(text)) AS chars, sum(length(CAST(text AS BLOB))) AS bytes FROM search_chunk GROUP BY scope ORDER BY scope"#,
    r#"UPDATE search_chunk SET dir_id = ? WHERE scope = ? AND ref_id = ? RETURNING id"#,
];
