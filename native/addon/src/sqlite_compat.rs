//! Synchronous SQLite compatibility contract. SQL/storage is owned by sqlite.rs;
//! this owner preserves live V8 callback identity, parameter and result semantics.
use crate::{
    host_methods::{function, method},
    route_response::*,
};
use napi_derive::napi;

fn undefined(p: L<'_>) -> Result<L<'_>> {
    p.from_value(&V::Undefined)
}
fn array(p: L<'_>) -> Result<L<'_>> {
    p.from_value(&V::Array(vec![]))
}
fn sql_code(code: f64) -> &'static str {
    // SQLite extended codes match exactly. Legacy primary-code lookup uses the low byte.
    let extended = if code.fract() == 0.0 { code as i64 } else { -1 };
    match extended {
        1555 => "SQLITE_CONSTRAINT_PRIMARYKEY",
        2067 => "SQLITE_CONSTRAINT_UNIQUE",
        787 => "SQLITE_CONSTRAINT_FOREIGNKEY",
        1299 => "SQLITE_CONSTRAINT_NOTNULL",
        275 => "SQLITE_CONSTRAINT_CHECK",
        1811 => "SQLITE_CONSTRAINT_TRIGGER",
        2579 => "SQLITE_CONSTRAINT_DATATYPE",
        531 => "SQLITE_CONSTRAINT_ROWID",
        _ => match code.trunc().rem_euclid(256.0) as u8 {
            3 => "SQLITE_INTERNAL",
            4 => "SQLITE_PERM",
            5 => "SQLITE_BUSY",
            6 => "SQLITE_LOCKED",
            7 => "SQLITE_NOMEM",
            8 => "SQLITE_READONLY",
            9 => "SQLITE_INTERRUPT",
            10 => "SQLITE_IOERR",
            11 => "SQLITE_CORRUPT",
            12 => "SQLITE_NOTFOUND",
            13 => "SQLITE_FULL",
            14 => "SQLITE_CANTOPEN",
            15 => "SQLITE_PROTOCOL",
            17 => "SQLITE_SCHEMA",
            18 => "SQLITE_TOOBIG",
            19 => "SQLITE_CONSTRAINT",
            20 => "SQLITE_MISMATCH",
            21 => "SQLITE_MISUSE",
            22 => "SQLITE_NOLFS",
            23 => "SQLITE_AUTH",
            26 => "SQLITE_NOTADB",
            _ => "SQLITE_ERROR",
        },
    }
}
fn normalize(e: L<'_>) -> Result<L<'_>> {
    let message = e.optional(c"message")?;
    if !message.nullish()? {
        // Use V8's regexp matching to preserve string units and accessor errors.
        let re = e
            .global()?
            .get(c"RegExp")?
            .construct(&[text(e, r"^MULTICC_SQLITE:(\d+):([\s\S]*)$")?])?;
        let matched = call(message, c"match", &[re])?;
        if matched.truthy()? {
            e.assign(c"errcode", num(e, matched.element(1)?.explicit_number()?)?)?;
            e.assign(c"message", matched.element(2)?)?;
            e.assign(c"code", text(e, "ERR_SQLITE_ERROR")?)?;
        }
    }
    if e.optional(c"errcode")?.is_number(25.)? {
        e.assign(c"nodeCode", e.get(c"code")?)?;
        e.assign(c"code", text(e, "SQLITE_RANGE")?)?;
        return Ok(e);
    }
    if e.kind()? != sys::ValueType::napi_object {
        return Ok(e);
    }
    let Some(code) = e.get(c"errcode")?.number_value()? else {
        return Ok(e);
    };
    let old = e.get(c"code")?;
    if old.kind()? == sys::ValueType::napi_string
        && call(old, c"startsWith", &[text(e, "SQLITE_")?])?.truthy()?
    {
        return Ok(e);
    }
    e.catch(|| {
        e.assign(c"nodeCode", old)?;
        e.assign(c"code", text(e, sql_code(code))?)
    })?;
    Ok(e)
}
fn guarded<'a>(p: L<'a>, run: impl FnOnce() -> Result<L<'a>>) -> Result<L<'a>> {
    match run() {
        Ok(v) => Ok(v),
        Err(error) => {
            let Some(e) = p.exception_value()? else {
                return Err(error);
            };
            Err(normalize(e)?.throw_error())
        }
    }
}
fn handle(db: L<'_>) -> Result<L<'_>> {
    let h = db.get(c"_handleRef")?;
    if !h.truthy()? {
        return Err(db
            .global()?
            .get(c"Error")?
            .construct(&[text(db, "database connection is not open")?])?
            .throw_error());
    }
    Ok(h)
}
fn init_database<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let db = a[0];
    let file = a[1];
    let options = if a[2].truthy()? {
        a[2]
    } else {
        fields(p, &[])?
    };
    db.assign(c"name", file)?;
    let ro = options.get(c"readOnly")?;
    let ro = if ro.nullish()? {
        options.get(c"readonly")?
    } else {
        ro
    };
    db.assign(c"readonly", flag(p, ro.truthy()?)?)?;
    let t = options.get(c"timeout")?;
    let finite = t.number_value()?.is_some_and(f64::is_finite);
    let t = if finite {
        options.get(c"timeout")?
    } else {
        num(p, 5000.)?
    };
    let timeout = t.number()?;
    if !(0. ..=2147483647.).contains(&timeout) {
        return Err(p
            .global()?
            .get(c"RangeError")?
            .construct(&[text(p, "invalid SQLite busy timeout")?])?
            .throw_error());
    }
    let h = guarded(p, || {
        p.get(c"RustDatabase")?.construct(&[
            file,
            db.get(c"readonly")?,
            flag(p, options.get(c"fileMustExist")?.truthy()?)?,
            num(p, timeout.trunc())?,
        ])
    })?;
    db.assign(c"_handleRef", h)?;
    undefined(p)
}
fn init_statement<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    a[0].assign(c"_database", a[1])?;
    a[0].assign(c"sourceSQL", a[2])?;
    a[0].assign(c"_raw", flag(p, false)?)?;
    call(a[0], c"columns", &[])?;
    undefined(p)
}
fn query<'a>(s: L<'a>, mode: L<'a>, params: L<'a>) -> Result<L<'a>> {
    let args = array(s)?;
    params.for_each(|v| {
        call(args, c"push", &[v])?;
        Ok(())
    })?;
    let first = args.element(0)?;
    let object = s.global()?.get(c"Object")?;
    let plain = if first.kind()? == sys::ValueType::napi_object {
        let proto = call(object, c"getPrototypeOf", &[first])?;
        proto.nullish()? || proto.equals(object.get(c"prototype")?)?
    } else {
        false
    };
    let named = fields(s, &[])?;
    if plain {
        call(args, c"shift", &[])?;
        call(object, c"entries", &[first])?.for_each(|entry| {
            let v = entry.element(1)?;
            named.define_key(entry.element(0)?, if v.nullish()? { null(s)? } else { v })
        })?;
    }
    let positional = array(s)?;
    args.for_each(|v| {
        call(
            positional,
            c"push",
            &[if v.nullish()? { null(s)? } else { v }],
        )?;
        Ok(())
    })?;
    guarded(s, || {
        call(
            call(s.get(c"_database")?, c"_handle", &[])?,
            c"query",
            &[s.get(c"sourceSQL")?, positional, named, mode],
        )
    })
}
fn rows<'a>(s: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let rows = result.get(c"rows")?;
    if s.get(c"_raw")?.truthy()? {
        return Ok(rows);
    }
    let out = array(s)?;
    rows.for_each(|values| {
        let row = fields(s, &[])?;
        let mut i = 0;
        result.get(c"columns")?.for_each(|name| {
            row.define_key(name, values.element(i)?)?;
            i += 1;
            Ok(())
        })?;
        call(out, c"push", &[row])?;
        Ok(())
    })?;
    Ok(out)
}
fn statement<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let s = a[0];
    let op = a[1].coerce_string()?.to_string_lossy();
    match op.as_str() {
        "query" => query(s, a[2], a[3]),
        "rows" => rows(s, a[2]),
        "columns" => guarded(p, || {
            call(
                call(s.get(c"_database")?, c"_handle", &[])?,
                c"columns",
                &[s.get(c"sourceSQL")?],
            )
        }),
        "raw" => {
            s.assign(c"_raw", flag(p, a[2].truthy()?)?)?;
            Ok(s)
        }
        "run" | "get" | "all" => {
            let mode = match op.as_str() {
                "run" => 0.,
                "get" => 1.,
                _ => 2.,
            };
            let result = call(s, c"_query", &[num(p, mode)?, a[2]])?;
            if mode == 0. {
                return fields(
                    p,
                    &[
                        ("changes", result.get(c"changes")?),
                        ("lastInsertRowid", result.get(c"lastInsertRowid")?),
                    ],
                );
            }
            let rows = call(s, c"_rows", &[result])?;
            if mode == 1. {
                rows.element(0)
            } else {
                Ok(rows)
            }
        }
        _ => Err(p.type_error("unknown SQLite statement operation")),
    }
}
fn invoke_transaction<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let h = call(p.get(c"database")?, c"_handle", &[])?;
    let id = guarded(p, || call(h, c"begin", &[p.get(c"mode")?]))?;
    let result = (|| {
        let v = call(p.get(c"callback")?, c"apply", &[a[0], a[1]])?;
        if v.truthy()? && v.get(c"then")?.kind()? == sys::ValueType::napi_function {
            return Err(p.type_error("transaction functions must be synchronous"));
        }
        Ok(v)
    })();
    let value = match result {
        Ok(v) => v,
        Err(error) => {
            let exception = p.exception_value()?;
            p.catch(|| call(h, c"finish", &[id, flag(p, false)?]))?;
            return match exception {
                Some(e) => Err(normalize(e)?.throw_error()),
                None => Err(error),
            };
        }
    };
    guarded(p, || call(h, c"finish", &[id, flag(p, true)?]))?;
    Ok(value)
}
fn transaction<'a>(p: L<'a>, db: L<'a>, callback: L<'a>) -> Result<L<'a>> {
    if callback.kind()? != sys::ValueType::napi_function {
        return Err(p.type_error("transaction() expects a function"));
    }
    let make = |mode: &str| -> Result<L<'a>> {
        let state = fields(
            p,
            &[
                ("database", db),
                ("callback", callback),
                ("mode", text(p, mode)?),
            ],
        )?;
        p.get(c"wrapTransaction")?.call_plain(&[function(
            state,
            "invoke",
            2,
            2,
            invoke_transaction,
        )?])
    };
    let deferred = make("")?;
    deferred.assign(c"default", deferred)?;
    deferred.assign(c"deferred", deferred)?;
    deferred.assign(c"immediate", make("IMMEDIATE")?)?;
    deferred.assign(c"exclusive", make("EXCLUSIVE")?)?;
    Ok(deferred)
}
fn database<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let db = a[0];
    let op = a[1].coerce_string()?.to_string_lossy();
    match op.as_str() {
        "handle" => handle(db),
        "open" => flag(p, db.get(c"_handleRef")?.truthy()?),
        "inTransaction" => {
            if !db.get(c"open")?.truthy()? {
                flag(p, false)
            } else {
                call(db, c"_handle", &[])?.get(c"isTransaction")
            }
        }
        "prepare" => p.get(c"CompatStatement")?.construct(&[db, a[2]]),
        "exec" => {
            guarded(p, || call(call(db, c"_handle", &[])?, c"exec", &[a[2]]))?;
            undefined(p)
        }
        "pragma" => {
            let source = a[2].from_value(&V::String(a[2].coerce_string()?))?;
            let sql = call(text(p, "PRAGMA ")?, c"concat", &[source])?;
            let rows = call(call(db, c"prepare", &[sql])?, c"all", &[])?;
            if a[3].optional(c"simple")?.truthy()? {
                if rows.get(c"length")?.truthy()? {
                    call(p.global()?.get(c"Object")?, c"values", &[rows.element(0)?])?.element(0)
                } else {
                    undefined(p)
                }
            } else {
                Ok(rows)
            }
        }
        "transaction" => transaction(p, db, a[2]),
        "close" => {
            if db.get(c"_handleRef")?.truthy()? {
                guarded(p, || call(db.get(c"_handleRef")?, c"close", &[]))?;
            }
            db.assign(c"_handleRef", null(p)?)?;
            Ok(db)
        }
        _ => Err(p.type_error("unknown SQLite database operation")),
    }
}
#[napi]
pub fn sqlite_compat_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(fields(
        p,
        &[
            (
                "initDatabase",
                method(&env, p, "initDatabase", 3, 3, init_database)?,
            ),
            (
                "initStatement",
                method(&env, p, "initStatement", 3, 3, init_statement)?,
            ),
            ("database", method(&env, p, "database", 2, 4, database)?),
            ("statement", method(&env, p, "statement", 2, 4, statement)?),
            (
                "normalizeError",
                method(&env, p, "normalizeError", 1, 1, |_, a| normalize(a[0]))?,
            ),
        ],
    )?
    .raw())
}
