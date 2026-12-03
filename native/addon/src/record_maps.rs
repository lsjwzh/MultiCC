//! Map membership and file decoding belong to RustSessionRecords. Per-facade
//! observer slots are V8-visible so an observer may retain the map and still
//! be collected as a cycle.
use crate::host_api::*;
use multicc_core::js::JsString;
use napi_derive::napi;

fn new_chat_table_slot(shared: L<'_>) -> Result<L<'_>> {
    if !shared.truthy()? || !shared.get(c"native")?.truthy()? {
        return Err(shared.type_error("chat session owner is required"));
    }
    fields(
        shared,
        &[
            ("native", shared.get(c"native")?),
            ("forget", null(shared)?),
            ("observers", shared.from_value(&V::Array(vec![]))?),
        ],
    )
}

fn notify<'a>(slot: L<'a>, key: L<'a>) -> Result<()> {
    if slot.get(c"forget")?.truthy()? {
        call(slot, c"forget", &[key])?;
    }
    slot.get(c"observers")?.for_each(|callback| {
        callback.call_plain(&[key])?;
        Ok(())
    })
}

#[napi]
pub fn chat_table_operations(env: Env, slots: Unknown<'_>) -> Result<sys::napi_value> {
    let slots = L::new(&env, slots);
    Ok(methods(
        slots,
        &[
            ("attach", 2, |slots, a| {
                call(slots, c"set", &[a[0], new_chat_table_slot(a[1])?])
            }),
            ("delete", 3, |slots, a| {
                let slot = call(slots, c"get", &[a[0]])?;
                let removed = a[2].call(a[0], &[a[1]])?;
                if removed.truthy()? {
                    notify(slot, a[1])?;
                }
                Ok(removed)
            }),
            ("clear", 3, |slots, a| {
                let mut keys = Vec::new();
                a[1].call(a[0], &[])?.for_each(|key| {
                    keys.push(key);
                    Ok(())
                })?;
                a[2].call_plain(&[])?;
                let slot = call(slots, c"get", &[a[0]])?;
                for key in keys {
                    notify(slot, key)?;
                }
                undef(slots)
            }),
            ("setForgetHook", 2, |slots, a| {
                set_hook(call(slots, c"get", &[a[0]])?, a[1], false)?;
                Ok(a[0])
            }),
            ("onForget", 2, |slots, a| {
                set_hook(call(slots, c"get", &[a[0]])?, a[1], true)?;
                Ok(a[0])
            }),
        ],
    )?
    .raw())
}

fn set_hook<'a>(slot: L<'a>, callback: L<'a>, append: bool) -> Result<()> {
    let callable = callback.kind()? == sys::ValueType::napi_function;
    if append {
        if callable {
            call(slot.get(c"observers")?, c"push", &[callback])?;
        }
        Ok(())
    } else {
        slot.set(c"forget", if callable { callback } else { null(slot)? })
    }
}

#[napi]
pub fn directory_records_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let class = p.get(c"DirectoryMap")?;
    let api = methods(
        p,
        &[
            ("createDirectoryTable", 1, |p, a| {
                if !callable(a[0].optional(c"native")?.optional(c"directoryEntries")?)? {
                    return Err(p.type_error("directory table requires the native state owner"));
                }
                p.get(c"DirectoryMap")?.construct(&[a[0]])
            }),
            ("corruptedStateError", 2, |p, a| {
                state_record_error(p, a[0], a[1])
            }),
            ("loadDirectories", 2, |p, a| {
                if !a[0].optional(c"native")?.truthy()? {
                    return Err(p.type_error("state owner is required"));
                }
                let result = call(a[0].get(c"native")?, c"loadDirectories", &[])?;
                if crate::js_iteration::read(result, c"errorKind")?.truthy()? {
                    return Err(state_record_error(p, a[1], result)?.throw_error());
                }
                Ok(result)
            }),
        ],
    )?;
    api.set(c"DirectoryMap", class)?;
    api.set(c"directoryOwner", p.get(c"ownerOf")?)?;
    Ok(api.raw())
}

fn state_record_error<'a>(p: L<'a>, file: L<'a>, result: L<'a>) -> Result<L<'a>> {
    let constructor = p
        .get(c"binding")?
        .get(c"stateStore")?
        .get(c"CorruptedStateError")?;
    let detail = result.optional(c"detail")?;
    let suffix = if detail.truthy()? {
        JsString::concat(&[&": ".into(), &result.get(c"detail")?.coerce_string()?])
    } else {
        JsString::new()
    };
    let kind = result.optional(c"errorKind")?;
    let (prefix, suffix, meta) = if kind.is_string("unreadable")? {
        (
            "unreadable state file ",
            suffix,
            fields(file, &[("file", file)])?,
        )
    } else if kind.is_string("envelope")? {
        (
            "state envelope missing in ",
            JsString::new(),
            fields(file, &[("file", file)])?,
        )
    } else {
        let raw = fallback(result.optional(c"raw")?, "".into())?;
        (
            "corrupt JSON in ",
            suffix,
            fields(file, &[("file", file), ("raw", raw)])?,
        )
    };
    let message = file.from_value(&V::String(JsString::concat(&[
        &prefix.into(),
        &file.coerce_string()?,
        &suffix,
    ])))?;
    constructor.construct(&[message, meta])
}
