//! Durable index owner. SQL execution uses the existing Rust SQLite driver port,
//! retaining injected constructors and synchronous transaction callbacks. Node
//! fs/crypto ports preserve host errors and Buffer inputs; remove these ports when
//! callers no longer require the Node-compatible injectable database contract.
mod presentation;
mod sql;
mod store;
use crate::host_api::*;
use napi_derive::napi;
use sql::*;
use std::ffi::CStr;

const TOKENIZE: &str = "unicode61 tokenchars '_-.$+'";
const SIGNATURE: &str = "bigram-v1|unicode61 tokenchars '_-.$+'";

fn push<'a>(a: L<'a>, v: L<'a>) -> Result<()> {
    call(a, c"push", &[v])?;
    Ok(())
}
fn len(v: L<'_>) -> Result<f64> {
    v.get(c"length")?.number()
}
fn str_or_empty(v: L<'_>) -> Result<L<'_>> {
    string(fallback(v, "".into())?)
}
fn null_string(v: L<'_>) -> Result<L<'_>> {
    if v.nullish()? {
        text(v, "")
    } else {
        string(v)
    }
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(v, c"trim", &[])
}
fn number_or_zero(v: L<'_>) -> Result<f64> {
    let n = v.explicit_number()?;
    Ok(if n.is_nan() { 0. } else { n })
}
fn integer(v: L<'_>) -> Result<L<'_>> {
    num(v, number_or_zero(v)?.floor().max(0.))
}
fn query<'a>(p: L<'a>, sql: &str, mode: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    let cache = p.get(c"cache")?;
    let key = text(p, sql)?;
    let mut stmt = call(cache, c"get", &[key])?;
    if stmt.undefined()? {
        stmt = call(p.get(c"db")?, c"prepare", &[key])?;
        call(cache, c"set", &[key, stmt])?;
    }
    call(stmt, mode, args)
}
fn exec(p: L<'_>, sql: &str) -> Result<()> {
    call(p.get(c"db")?, c"exec", &[text(p, sql)?])?;
    Ok(())
}
fn pragma<'a>(p: L<'a>, sql: &str) -> Result<L<'a>> {
    if sql.contains('=') {
        return call(p.get(c"db")?, c"pragma", &[text(p, sql)?]);
    }
    call(
        p.get(c"db")?,
        c"pragma",
        &[text(p, sql)?, fields(p, &[("simple", flag(p, true)?)])?],
    )
}
fn warn(p: L<'_>, message: &str) -> Result<()> {
    let logger = p.get(c"logger")?;
    if !logger.nullish()? {
        let f = logger.get(c"warn")?;
        if !f.nullish()? {
            f.call(logger, &[text(p, message)?])?;
        }
    }
    Ok(())
}
fn hash<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let h = p
        .get(c"crypto")?
        .get(c"createHash")?
        .call_plain(&[text(p, "sha1")?])?;
    call(h, c"update", &[a[0], text(p, "utf8")?])?;
    call(
        call(h, c"digest", &[text(p, "hex")?])?,
        c"slice",
        &[num(p, 0.)?, num(p, 16.)?],
    )
}
fn probe<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cached = p.get(c"probed")?;
    if !cached.nullish()? {
        return Ok(cached);
    }
    let mut db = None;
    let ok=p.catch(|| {
        let d=a[0].construct(&[text(p,":memory:")?])?; db=Some(d);
        call(d,c"exec",&[text(p,&format!("CREATE VIRTUAL TABLE probe USING fts5(tokens, content='', contentless_delete=1, detail=full, tokenize=\"{TOKENIZE}\")"))?])?;
        let stmt=call(d,c"prepare",&[text(p,"INSERT INTO probe(rowid, tokens) VALUES (?, ?)")?])?;
        call(stmt,c"run",&[num(p,1.)?,text(p,"全文 文检 检索")?])?;
        let stmt=call(d,c"prepare",&[text(p,"SELECT count(*) AS c FROM probe WHERE probe MATCH ?")?])?;
        Ok(call(stmt,c"get",&[text(p,"\"检索\"")?])?.optional(c"c")?.explicit_number()? == 1.)
    })?.unwrap_or(false);
    let result = flag(p, ok)?;
    p.set(c"probed", result)?;
    if let Some(db) = db {
        p.catch(|| call(db, c"close", &[]))?;
    }
    Ok(result)
}
fn empty_search<'a>(p: L<'a>, mode: &str) -> Result<L<'a>> {
    fields(
        p,
        &[
            ("mode", text(p, mode)?),
            ("terms", array(p)?),
            ("results", array(p)?),
        ],
    )
}
fn counts(p: L<'_>, inserted: f64, updated: f64, skipped: f64) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("inserted", num(p, inserted)?),
            ("updated", num(p, updated)?),
            ("skipped", num(p, skipped)?),
        ],
    )
}
fn unavailable<'a>(p: L<'a>, reason: &str) -> Result<L<'a>> {
    warn(p, &format!("search_index_unavailable: {reason}"))?;
    p.set(c"reason", text(p, reason)?)?;
    let out = methods(
        p,
        &[
            ("upsert", 0, |p, _| counts(p, 0., 0., 0.)),
            ("removeRefs", 0, |p, _| num(p, 0.)),
            ("pruneRef", 0, |p, _| num(p, 0.)),
            ("readMarker", 0, |p, _| null(p)),
            ("writeMarker", 0, |p, _| undef(p)),
            ("listMarkers", 0, |p, _| array(p)),
            ("dropMarkers", 0, |p, _| num(p, 0.)),
            ("listRefs", 0, |p, _| array(p)),
            ("updateRefDirId", 0, |p, _| num(p, 0.)),
            ("hashesBefore", 0, |p, _| array(p)),
            ("search", 0, |p, _| empty_search(p, "unavailable")),
            ("stats", 0, |p, _| {
                fields(
                    p,
                    &[
                        ("available", flag(p, false)?),
                        ("reason", p.get(c"reason")?),
                        ("dbFile", p.get(c"dbFile")?),
                        ("scopes", array(p)?),
                        ("emptyRefs", num(p, 0.)?),
                    ],
                )
            }),
            ("close", 0, |p, _| undef(p)),
        ],
    )?;
    out.set(c"available", flag(p, false)?)?;
    out.set(c"reason", text(p, reason)?)?;
    out.set(c"dbFile", p.get(c"dbFile")?)?;
    out.freeze()
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let file = options.get(c"dbFile")?;
    if file.kind()? != sys::ValueType::napi_string || !file.truthy()? {
        return Err(file.type_error("search index requires a dbFile"));
    }
    let p = spread(ports)?;
    p.set(c"dbFile", file)?;
    p.set(
        c"logger",
        with_default(options.get(c"logger")?, p.global()?.get(c"console")?)?,
    )?;
    let mut ctor = options.get(c"Database")?;
    if !ctor.truthy()? {
        ctor = p.get(c"databaseConstructor")?.call_plain(&[])?;
    }
    let custom = options.get(c"probe")?;
    let available = if custom.truthy()? {
        custom.call_plain(&[ctor])?
    } else {
        probe(ports, &mut [ctor])?
    };
    if !available.truthy()? {
        return unavailable(p, "fts5_unavailable");
    }
    let memory = file.is_string(":memory:")?;
    if !memory {
        let dir = call(p.get(c"path")?, c"dirname", &[file])?;
        call(
            p.get(c"fs")?,
            c"mkdirSync",
            &[dir, fields(p, &[("recursive", flag(p, true)?)])?],
        )?;
    }
    // Preserve the original catch boundary: directory creation throws; opening,
    // schema rebuild and chmod failures return an unavailable frozen index.
    let opened = (|| -> Result<()> {
        let db = ctor.construct(&[file, fields(p, &[("timeout", num(p, 5000.)?)])?])?;
        p.set(c"db", db)?;
        p.set(c"cache", p.global()?.get(c"Map")?.construct(&[])?)?;
        pragma(p, "journal_mode = WAL")?;
        pragma(p, "synchronous = NORMAL")?;
        let version = number_or_zero(pragma(p, "user_version")?)?;
        let mut signature = String::new();
        if version != 0. {
            signature = p
                .catch(|| {
                    fold_string(str_or_empty(
                        query(
                            p,
                            "SELECT value FROM search_meta WHERE key = 'signature'",
                            c"get",
                            &[],
                        )?
                        .optional(c"value")?,
                    )?)
                })?
                .unwrap_or_default();
        }
        if version != 0. && (version != 2. || signature != SIGNATURE) {
            warn(
                p,
                &format!(
                    "search_index_rebuild: schema or tokenizer changed (was {version}/{})",
                    if signature.is_empty() {
                        "none"
                    } else {
                        &signature
                    }
                ),
            )?;
            exec(p,"DROP TABLE IF EXISTS search_fts; DROP TABLE IF EXISTS search_chunk; DROP TABLE IF EXISTS search_meta;")?;
        }
        exec(
            p,
            "CREATE TABLE IF NOT EXISTS search_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        )?;
        exec(p,"CREATE TABLE IF NOT EXISTS search_chunk (id INTEGER PRIMARY KEY, scope TEXT NOT NULL, ref_id TEXT NOT NULL, ord INTEGER NOT NULL DEFAULT 0, item_id TEXT NOT NULL DEFAULT '', kind TEXT NOT NULL DEFAULT '', dir_id TEXT NOT NULL DEFAULT '', task_id TEXT NOT NULL DEFAULT '', text TEXT NOT NULL, content_hash TEXT NOT NULL, updated_at INTEGER NOT NULL DEFAULT 0, source_mtime INTEGER NOT NULL DEFAULT 0)")?;
        for sql in ["CREATE UNIQUE INDEX IF NOT EXISTS search_chunk_unit ON search_chunk(scope, ref_id, ord)","CREATE INDEX IF NOT EXISTS search_chunk_ref ON search_chunk(scope, ref_id)","CREATE INDEX IF NOT EXISTS search_chunk_dir ON search_chunk(scope, dir_id)","CREATE INDEX IF NOT EXISTS search_chunk_task ON search_chunk(scope, task_id)"] {exec(p,sql)?;}
        exec(p,&format!("CREATE VIRTUAL TABLE IF NOT EXISTS search_fts USING fts5(tokens, content='', contentless_delete=1, detail=full, tokenize=\"{TOKENIZE}\")"))?;
        query(
            p,
            "INSERT OR REPLACE INTO search_meta(key, value) VALUES (?, ?)",
            c"all",
            &[text(p, "signature")?, text(p, SIGNATURE)?],
        )?;
        pragma(p, "user_version = 2")?;
        if !memory {
            for suffix in ["", "-wal", "-shm"] {
                let target = call(file, c"concat", &[text(p, suffix)?])?;
                if let Err(e) = call(p.get(c"fs")?, c"chmodSync", &[target, num(p, 384.)?]) {
                    if let Some(ex) = p.exception_value()? {
                        if !ex.get(c"code")?.is_string("ENOENT")? {
                            return Err(ex.throw_error());
                        }
                    } else {
                        return Err(e);
                    }
                }
            }
        }
        Ok(())
    })();
    if let Err(e) = opened {
        let message = if let Some(ex) = p.exception_value()? {
            fold_string(ex.get(c"message")?)?
        } else {
            e.reason
        };
        p.catch(|| call(p.get(c"db")?, c"close", &[]))?;
        return unavailable(p, &format!("open_failed: {message}"));
    }
    store::attach(p)
}

#[napi]
pub fn search_index_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"probed", null(p)?)?;
    let out = defaulted_methods(
        p,
        &[
            ("createSearchIndex", 0, 1, create),
            ("hashOf", 1, 1, hash),
            ("probeFts5", 1, 1, probe),
            ("highlightTerms", 1, 1, |p, a| presentation::terms(p, a[0])),
            ("buildSnippet", 2, 2, |p, a| {
                presentation::snippet(p, a[0], a[1])
            }),
            ("escapeLike", 1, 1, |_, a| presentation::escape(a[0])),
        ],
    )?;
    for (key, value) in [
        ("SCHEMA_VERSION", 2.),
        ("DEFAULT_LIMIT", 20.),
        ("MAX_LIMIT", 50.),
        ("MAX_QUERY_CHARS", 200.),
    ] {
        out.define_key(text(p, key)?, num(p, value)?)?;
    }
    for (key, value) in [
        ("TOKENIZER_SIGNATURE", "bigram-v1"),
        ("TOKENIZE_OPTION", TOKENIZE),
        ("MATCH_SQL", MATCH_SQL),
        ("LIKE_SQL", LIKE_SQL),
    ] {
        out.define_key(text(p, key)?, text(p, value)?)?;
    }
    Ok(out.raw())
}
