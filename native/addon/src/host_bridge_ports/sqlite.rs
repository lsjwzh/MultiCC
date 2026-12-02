//! Native host bridge port replacing `src/native/sqlite-ports.js`.
use super::*;
use std::ffi::{c_void, CString};

const RUNTIME_REQUIREMENT: &str = "与当前平台和架构匹配的 Rust SQLite 模块";
const UNAVAILABLE_MESSAGE: &str = "Rust SQLite 模块不可用；请安装与平台和架构匹配的完整 MultiCC 包，源码运行请先执行 npm run build:rust 并设置 MULTICC_RUST_PREBUILT_DIR。";
const RUNTIME_UNAVAILABLE_MESSAGE: &str = "SQLite 不可用，需要与当前平台和架构匹配的 Rust SQLite 模块；请安装完整 MultiCC 包，源码运行先执行 npm run build:rust 并配置 MULTICC_RUST_PREBUILT_DIR。";

struct ThisFnData {
    state_ref: sys::napi_ref,
    require_new: bool,
    run: Box<dyn for<'a> Fn(L<'a>, L<'a>, L<'a>, &[L<'a>]) -> Result<L<'a>>>,
}

unsafe extern "C" fn finalize_this_fn(env: sys::napi_env, data: *mut c_void, _hint: *mut c_void) {
    if data.is_null() {
        return;
    }
    let boxed = unsafe { Box::from_raw(data as *mut ThisFnData) };
    if !boxed.state_ref.is_null() {
        let _ = unsafe { sys::napi_delete_reference(env, boxed.state_ref) };
    }
}

unsafe extern "C" fn call_this_fn(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    let exec = || -> Result<sys::napi_value> {
        let mut argc: usize = 0;
        let mut this_raw = std::ptr::null_mut();
        let mut data_raw = std::ptr::null_mut();
        napi::check_status!(unsafe {
            sys::napi_get_cb_info(
                env,
                info,
                &mut argc,
                std::ptr::null_mut(),
                &mut this_raw,
                &mut data_raw,
            )
        })?;
        let mut raw_args = vec![std::ptr::null_mut(); argc];
        if argc > 0 {
            napi::check_status!(unsafe {
                sys::napi_get_cb_info(
                    env,
                    info,
                    &mut argc,
                    raw_args.as_mut_ptr(),
                    &mut this_raw,
                    &mut data_raw,
                )
            })?;
        }
        let data = unsafe { &*(data_raw as *const ThisFnData) };
        let mut state_raw = std::ptr::null_mut();
        napi::check_status!(unsafe {
            sys::napi_get_reference_value(env, data.state_ref, &mut state_raw)
        })?;
        let state_val = L::from_raw(env, state_raw);
        let target = if data.require_new {
            let mut new_target_raw = std::ptr::null_mut();
            napi::check_status!(unsafe {
                sys::napi_get_new_target(env, info, &mut new_target_raw)
            })?;
            if new_target_raw.is_null() {
                return Err(
                    state_val.type_error("Class constructor cannot be invoked without 'new'")
                );
            }
            L::from_raw(env, new_target_raw)
        } else {
            undef(state_val)?
        };
        let this_val = L::from_raw(env, this_raw);
        let args: Vec<L<'_>> = raw_args
            .into_iter()
            .map(|raw| L::from_raw(env, raw))
            .collect();
        Ok((data.run)(state_val, this_val, target, &args)?.raw())
    };
    match exec() {
        Ok(v) => v,
        Err(err) => {
            let mut pending = false;
            let _ = unsafe { sys::napi_is_exception_pending(env, &mut pending) };
            if !pending {
                let msg = CString::new(err.reason.as_str()).unwrap_or_default();
                let _ = unsafe { sys::napi_throw_error(env, std::ptr::null(), msg.as_ptr()) };
            }
            std::ptr::null_mut()
        }
    }
}

pub(super) fn create_this_fn<'a>(
    p: L<'a>,
    name: &'static CStr,
    length: f64,
    state_val: L<'a>,
    require_new: bool,
    run: impl for<'b> Fn(L<'b>, L<'b>, &[L<'b>]) -> Result<L<'b>> + 'static,
) -> Result<L<'a>> {
    create_target_fn(
        p,
        name,
        length,
        state_val,
        require_new,
        move |state, this, _, args| run(state, this, args),
    )
}

pub(super) fn create_target_fn<'a>(
    p: L<'a>,
    name: &'static CStr,
    length: f64,
    state_val: L<'a>,
    require_new: bool,
    run: impl for<'b> Fn(L<'b>, L<'b>, L<'b>, &[L<'b>]) -> Result<L<'b>> + 'static,
) -> Result<L<'a>> {
    let env_raw = p.env();
    let mut state_ref = std::ptr::null_mut();
    napi::check_status!(unsafe {
        sys::napi_create_reference(env_raw, state_val.raw(), 1, &mut state_ref)
    })?;
    let data = Box::into_raw(Box::new(ThisFnData {
        state_ref,
        require_new,
        run: Box::new(run),
    }));
    let mut raw_fn = std::ptr::null_mut();
    let create_status = unsafe {
        sys::napi_create_function(
            env_raw,
            name.as_ptr(),
            name.to_bytes().len() as isize,
            Some(call_this_fn),
            data as *mut c_void,
            &mut raw_fn,
        )
    };
    if create_status != sys::Status::napi_ok {
        unsafe { finalize_this_fn(env_raw, data as *mut c_void, std::ptr::null_mut()) };
        return Err(napi::Error::from_status(napi::Status::from(create_status)));
    }
    let fin_status = unsafe {
        sys::napi_add_finalizer(
            env_raw,
            raw_fn,
            data as *mut c_void,
            Some(finalize_this_fn),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if fin_status != sys::Status::napi_ok {
        unsafe { finalize_this_fn(env_raw, data as *mut c_void, std::ptr::null_mut()) };
        return Err(napi::Error::from_status(napi::Status::from(fin_status)));
    }
    let f = L::from_raw(env_raw, raw_fn);
    let obj_ctor = p.global()?.get(c"Object")?;
    call(
        obj_ctor,
        c"defineProperty",
        &[
            f,
            text(p, "length")?,
            fields(
                p,
                &[
                    ("value", num(p, length)?),
                    ("writable", flag(p, false)?),
                    ("enumerable", flag(p, false)?),
                    ("configurable", flag(p, true)?),
                ],
            )?,
        ],
    )?;
    Ok(f)
}

fn define_proto_method<'a>(proto: L<'a>, key: &str, fn_val: L<'a>) -> Result<()> {
    let obj_ctor = proto.global()?.get(c"Object")?;
    call(
        obj_ctor,
        c"defineProperty",
        &[
            proto,
            text(proto, key)?,
            fields(
                proto,
                &[
                    ("value", fn_val),
                    ("writable", flag(proto, true)?),
                    ("enumerable", flag(proto, false)?),
                    ("configurable", flag(proto, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}

fn define_proto_getter<'a>(proto: L<'a>, key: &str, getter_fn: L<'a>) -> Result<()> {
    let obj_ctor = proto.global()?.get(c"Object")?;
    call(
        obj_ctor,
        c"defineProperty",
        &[
            proto,
            text(proto, key)?,
            fields(
                proto,
                &[
                    ("get", getter_fn),
                    ("enumerable", flag(proto, false)?),
                    ("configurable", flag(proto, true)?),
                ],
            )?,
        ],
    )?;
    Ok(())
}

fn args_to_array<'a>(anchor: L<'a>, args: &[L<'a>]) -> Result<L<'a>> {
    let arr = array(anchor)?;
    for &arg in args {
        call(arr, c"push", &[arg])?;
    }
    Ok(arr)
}

unsafe extern "C" fn sqlite_unavailable_error_ctor(
    env: sys::napi_env,
    info: sys::napi_callback_info,
) -> sys::napi_value {
    run_error_ctor::<1>(env, info, |anchor, args, proto| {
        let err = anchor
            .global()?
            .get(c"Error")?
            .construct(&[text(anchor, UNAVAILABLE_MESSAGE)?])?;
        call(
            anchor.global()?.get(c"Object")?,
            c"setPrototypeOf",
            &[err, proto],
        )?;
        err.set(c"code", text(anchor, "SQLITE_RUNTIME_UNAVAILABLE")?)?;
        err.set(c"name", text(anchor, "SqliteUnavailableError")?)?;
        if args[0].truthy()? {
            err.set(c"cause", args[0])?;
        }
        Ok(err)
    })
}

fn load_sqlite_module<'a>(st: L<'a>) -> Result<L<'a>> {
    let cached = st.get(c"nativeAddon")?;
    if cached.truthy()? {
        return Ok(cached);
    }
    let err_ctor = st.get(c"SqliteUnavailableError")?;
    let loaded = (|| -> Result<L<'a>> {
        let addon = native(st)?;
        let pv = addon.get(c"protocolVersion")?;
        let proto_ver = if pv.kind()? == sys::ValueType::napi_function {
            pv.call(addon, &[])?
        } else {
            undef(st)?
        };
        if !proto_ver.is_number(1.0)?
            || addon.get(c"RustDatabase")?.kind()? != sys::ValueType::napi_function
        {
            let mismatch = st
                .global()?
                .get(c"Error")?
                .construct(&[text(st, "rust_sqlite_protocol_mismatch")?])?;
            return Err(mismatch.throw_error());
        }
        Ok(addon)
    })();
    match loaded {
        Ok(addon) => {
            st.set(c"nativeAddon", addon)?;
            Ok(addon)
        }
        Err(err) => {
            let cause = match st.exception_value()? {
                Some(e) => e,
                None => st
                    .global()?
                    .get(c"Error")?
                    .construct(&[text(st, &err.reason)?])?,
            };
            Err(err_ctor.construct(&[cause])?.throw_error())
        }
    }
}

fn get_compat<'a>(st: L<'a>) -> Result<L<'a>> {
    let cached = st.get(c"compatApi")?;
    if cached.truthy()? {
        return Ok(cached);
    }
    let addon = load_sqlite_module(st)?;
    let wrap_tx = function(st, "wrapTransaction", 1, 1, |p, a| {
        let invoke = a[0];
        create_this_fn(p, c"", 0.0, invoke, false, |inv, this_val, args| {
            let arr = args_to_array(inv, args)?;
            inv.call_plain(&[this_val, arr])
        })
    })?;
    let compat_opts = fields(
        st,
        &[
            ("RustDatabase", addon.get(c"RustDatabase")?),
            ("CompatStatement", st.get(c"CompatStatement")?),
            ("wrapTransaction", wrap_tx),
        ],
    )?;
    let api = call(addon, c"sqliteCompatApi", &[compat_opts])?;
    st.set(c"compatApi", api)?;
    Ok(api)
}

fn resolve_rt<'a>(rs: L<'a>) -> Result<L<'a>> {
    let cached = rs.get(c"api")?;
    if cached.truthy()? {
        return Ok(cached);
    }
    let driver = rs.get(c"driver")?;
    let attempt = (|| -> Result<L<'a>> {
        let addon = load_sqlite_module(driver)?;
        let api_opts = fields(
            rs,
            &[
                ("loadDatabase", rs.get(c"loadDatabase")?),
                ("existsSync", rs.get(c"existsSync")?),
            ],
        )?;
        call(addon, c"ccSwitchDatabaseApi", &[api_opts])
    })();
    match attempt {
        Ok(api) => {
            rs.set(c"api", api)?;
            Ok(api)
        }
        Err(err) => {
            let Some(exc) = rs.exception_value()? else {
                return Err(err);
            };
            if exc.instance_of(driver.get(c"SqliteUnavailableError")?)? {
                undef(rs)
            } else {
                Err(exc.throw_error())
            }
        }
    }
}

fn get_status_impl<'a>(rs: L<'a>, file: L<'a>) -> Result<L<'a>> {
    let runtime = resolve_rt(rs)?;
    if runtime.truthy()? {
        return call(runtime, c"getStatus", &[file]);
    }
    let db_path = if file.truthy()? {
        rs.global()?.get(c"String")?.call_plain(&[file])?
    } else {
        text(rs, "")?
    };
    let db_found = db_path.truthy()? && rs.get(c"existsSync")?.call_plain(&[db_path])?.truthy()?;
    let reason = if db_found {
        "native-runtime-unavailable"
    } else {
        "database-not-found"
    };
    let message = if db_found {
        text(rs, RUNTIME_UNAVAILABLE_MESSAGE)?
    } else {
        cat(
            rs,
            &[
                text(rs, "CC-Switch database was not found at ")?,
                db_path,
                text(rs, ".")?,
            ],
        )?
    };
    fields(
        rs,
        &[
            ("available", flag(rs, false)?),
            ("dbFound", flag(rs, db_found)?),
            ("dbPath", db_path),
            ("reason", text(rs, reason)?),
            ("message", message),
        ],
    )
}

pub(super) fn create<'a>(p: L<'a>) -> Result<L<'a>> {
    let err_ctor = define_error_ctor(
        p,
        c"SqliteUnavailableError",
        1.0,
        Some(sqlite_unavailable_error_ctor),
    )?;
    let st = state(
        p,
        &[
            ("SqliteUnavailableError", err_ctor),
            ("nativeAddon", undef(p)?),
            ("compatApi", undef(p)?),
        ],
    )?;

    // CompatStatement
    let compat_statement =
        create_this_fn(p, c"CompatStatement", 2.0, st, true, |s, this_val, args| {
            let db = args.first().copied().unwrap_or(undef(s)?);
            let sql = args.get(1).copied().unwrap_or(undef(s)?);
            call(get_compat(s)?, c"initStatement", &[this_val, db, sql])?;
            undef(s)
        })?;
    let stmt_proto = compat_statement.get(c"prototype")?;
    define_proto_method(
        stmt_proto,
        "_query",
        create_this_fn(p, c"_query", 2.0, st, false, |s, this_val, args| {
            let mode = args.first().copied().unwrap_or(undef(s)?);
            let params = args.get(1).copied().unwrap_or(undef(s)?);
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "query")?, mode, params],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "_rows",
        create_this_fn(p, c"_rows", 1.0, st, false, |s, this_val, args| {
            let result = args.first().copied().unwrap_or(undef(s)?);
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "rows")?, result],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "run",
        create_this_fn(p, c"run", 0.0, st, false, |s, this_val, args| {
            let params = args_to_array(s, args)?;
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "run")?, params],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "get",
        create_this_fn(p, c"get", 0.0, st, false, |s, this_val, args| {
            let params = args_to_array(s, args)?;
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "get")?, params],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "all",
        create_this_fn(p, c"all", 0.0, st, false, |s, this_val, args| {
            let params = args_to_array(s, args)?;
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "all")?, params],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "iterate",
        create_this_fn(p, c"iterate", 0.0, st, false, |s, this_val, args| {
            let rows = call(this_val, c"all", args)?;
            let sym_iter = s.global()?.get(c"Symbol")?.get(c"iterator")?;
            let iter_fn = rows.get_key(sym_iter)?;
            iter_fn.call(rows, &[])
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "raw",
        create_this_fn(p, c"raw", 0.0, st, false, |s, this_val, args| {
            let enabled = match args.first().copied() {
                Some(v) if !v.undefined()? => v,
                _ => flag(s, true)?,
            };
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "raw")?, enabled],
            )
        })?,
    )?;
    define_proto_method(
        stmt_proto,
        "columns",
        create_this_fn(p, c"columns", 0.0, st, false, |s, this_val, _args| {
            call(
                get_compat(s)?,
                c"statement",
                &[this_val, text(s, "columns")?],
            )
        })?,
    )?;
    st.set(c"CompatStatement", compat_statement)?;

    // CompatDatabase
    let compat_database =
        create_this_fn(p, c"CompatDatabase", 1.0, st, true, |s, this_val, args| {
            let file = args.first().copied().unwrap_or(undef(s)?);
            let options = match args.get(1).copied() {
                Some(v) if !v.undefined()? => v,
                _ => fields(s, &[])?,
            };
            call(get_compat(s)?, c"initDatabase", &[this_val, file, options])?;
            undef(s)
        })?;
    let db_proto = compat_database.get(c"prototype")?;
    define_proto_method(
        db_proto,
        "_handle",
        create_this_fn(p, c"_handle", 0.0, st, false, |s, this_val, _args| {
            call(get_compat(s)?, c"database", &[this_val, text(s, "handle")?])
        })?,
    )?;
    define_proto_getter(
        db_proto,
        "backend",
        create_this_fn(p, c"get backend", 0.0, st, false, |s, _this_val, _args| {
            text(s, "rust")
        })?,
    )?;
    define_proto_getter(
        db_proto,
        "open",
        create_this_fn(p, c"get open", 0.0, st, false, |s, this_val, _args| {
            call(get_compat(s)?, c"database", &[this_val, text(s, "open")?])
        })?,
    )?;
    define_proto_getter(
        db_proto,
        "inTransaction",
        create_this_fn(
            p,
            c"get inTransaction",
            0.0,
            st,
            false,
            |s, this_val, _args| {
                call(
                    get_compat(s)?,
                    c"database",
                    &[this_val, text(s, "inTransaction")?],
                )
            },
        )?,
    )?;
    define_proto_method(
        db_proto,
        "prepare",
        create_this_fn(p, c"prepare", 1.0, st, false, |s, this_val, args| {
            let sql = args.first().copied().unwrap_or(undef(s)?);
            call(
                get_compat(s)?,
                c"database",
                &[this_val, text(s, "prepare")?, sql],
            )
        })?,
    )?;
    define_proto_method(
        db_proto,
        "exec",
        create_this_fn(p, c"exec", 1.0, st, false, |s, this_val, args| {
            let sql = args.first().copied().unwrap_or(undef(s)?);
            call(
                get_compat(s)?,
                c"database",
                &[this_val, text(s, "exec")?, sql],
            )
        })?,
    )?;
    define_proto_method(
        db_proto,
        "pragma",
        create_this_fn(p, c"pragma", 1.0, st, false, |s, this_val, args| {
            let source = args.first().copied().unwrap_or(undef(s)?);
            let options = match args.get(1).copied() {
                Some(v) if !v.undefined()? => v,
                _ => fields(s, &[])?,
            };
            call(
                get_compat(s)?,
                c"database",
                &[this_val, text(s, "pragma")?, source, options],
            )
        })?,
    )?;
    define_proto_method(
        db_proto,
        "transaction",
        create_this_fn(p, c"transaction", 1.0, st, false, |s, this_val, args| {
            let fn_arg = args.first().copied().unwrap_or(undef(s)?);
            call(
                get_compat(s)?,
                c"database",
                &[this_val, text(s, "transaction")?, fn_arg],
            )
        })?,
    )?;
    define_proto_method(
        db_proto,
        "close",
        create_this_fn(p, c"close", 0.0, st, false, |s, this_val, _args| {
            call(get_compat(s)?, c"database", &[this_val, text(s, "close")?])
        })?,
    )?;
    define_proto_method(
        db_proto,
        "unwrap",
        create_this_fn(p, c"unwrap", 0.0, st, false, |_s, this_val, _args| {
            call(this_val, c"_handle", &[])
        })?,
    )?;
    st.set(c"CompatDatabase", compat_database)?;

    let database_constructor = function(st, "databaseConstructor", 0, 0, |s, _| {
        s.get(c"CompatDatabase")
    })?;
    st.set(c"databaseConstructor", database_constructor)?;

    let load_module_fn = function(st, "loadSqliteModule", 0, 0, |s, _| load_sqlite_module(s))?;
    let normalize_error = function(st, "normalizeError", 1, 1, |s, a| {
        call(get_compat(s)?, c"normalizeError", &[a[0]])
    })?;
    let is_available = function(st, "isSqliteAvailable", 0, 0, |s, _| {
        let ok = s.catch(|| {
            let db_ctor = s.get(c"CompatDatabase")?;
            let db = db_ctor.construct(&[text(s, ":memory:")?])?;
            call(db, c"close", &[])?;
            Ok(())
        })?;
        flag(s, ok.is_some())
    })?;
    let unavailable_msg_fn = function(st, "sqliteUnavailableMessage", 0, 0, |s, _| {
        text(s, RUNTIME_UNAVAILABLE_MESSAGE)
    })?;

    let create_runtime = function(st, "createSqliteRuntime", 0, 1, |s, a| {
        let opts = if a[0].undefined()? {
            fields(s, &[])?
        } else {
            a[0]
        };
        let load_db = opts.get(c"loadDatabase")?;
        let load_db = if load_db.undefined()? {
            s.get(c"databaseConstructor")?
        } else {
            load_db
        };
        let exists_sync = opts.get(c"existsSync")?;
        let exists_sync = if exists_sync.undefined()? {
            require(s, "fs")?.get(c"existsSync")?
        } else {
            exists_sync
        };
        let rt_state = state(
            s,
            &[
                ("driver", s),
                ("loadDatabase", load_db),
                ("existsSync", exists_sync),
                ("api", undef(s)?),
            ],
        )?;
        let get_status = function(rt_state, "getStatus", 1, 1, |rs, args| {
            get_status_impl(rs, args[0])
        })?;
        let probe = function(rt_state, "probe", 0, 0, |rs, _| {
            let runtime = resolve_rt(rs)?;
            if runtime.truthy()? {
                return call(runtime, c"probe", &[]);
            }
            let cause = rs
                .get(c"driver")?
                .get(c"SqliteUnavailableError")?
                .construct(&[])?;
            fields(
                rs,
                &[
                    ("available", flag(rs, false)?),
                    ("reason", text(rs, "native-runtime-unavailable")?),
                    ("cause", cause),
                ],
            )
        })?;
        let open_readonly = function(rt_state, "openReadonly", 2, 2, |rs, args| {
            let runtime = resolve_rt(rs)?;
            if runtime.truthy()? {
                return call(runtime, c"openReadonly", &[args[0], args[1]]);
            }
            let status = get_status_impl(rs, args[0])?;
            let err = rs
                .global()?
                .get(c"Error")?
                .construct(&[status.get(c"message")?])?;
            err.set(c"reason", status.get(c"reason")?)?;
            err.set(
                c"code",
                text(
                    rs,
                    if status.get(c"dbFound")?.truthy()? {
                        "SQLITE_NATIVE_RUNTIME_UNAVAILABLE"
                    } else {
                        "CC_SWITCH_DB_NOT_FOUND"
                    },
                )?,
            )?;
            Err(err.throw_error())
        })?;
        fields(
            s,
            &[
                ("getStatus", get_status),
                ("probe", probe),
                ("openReadonly", open_readonly),
            ],
        )
    })?;

    fields(
        p,
        &[
            ("createSqliteRuntime", create_runtime),
            ("RUNTIME_REQUIREMENT", text(p, RUNTIME_REQUIREMENT)?),
            ("sqliteUnavailableMessage", unavailable_msg_fn),
            ("CompatDatabase", compat_database),
            ("CompatStatement", compat_statement),
            ("DEFAULT_TIMEOUT_MS", num(p, 5000.0)?),
            ("SqliteUnavailableError", err_ctor),
            ("databaseConstructor", database_constructor),
            ("isSqliteAvailable", is_available),
            ("loadSqliteModule", load_module_fn),
            ("normalizeError", normalize_error),
        ],
    )
}
