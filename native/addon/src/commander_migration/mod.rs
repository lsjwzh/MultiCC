//! Commander provisioning and readiness for directories discovered during upgrade.
mod run;
mod selection;
mod state;
use crate::event_push_ports::util::*;
use napi_derive::napi;

const LABEL: &str = "🫡 Agent Commander";

fn clean(v: L<'_>) -> Result<L<'_>> {
    if v.kind()? == sys::ValueType::napi_string {
        call(v, c"trim", &[])
    } else {
        text(v, "")
    }
}
fn typed<'a>(record: L<'a>, id: L<'a>) -> Result<bool> {
    Ok(record.truthy()?
        && record.get(c"kind")?.is_string("chat")?
        && record.get(c"type")?.is_string("commander")?
        && !record.get(c"ephemeral")?.truthy()?
        && record.get(c"dirId")?.equals(id)?)
}
fn compare<'a>(left: L<'a>, right: L<'a>) -> Result<L<'a>> {
    call(left, c"localeCompare", &[right])
}
fn public_code<'a>(v: L<'a>, fallback: &str) -> Result<L<'a>> {
    let mut code = v.optional(c"code")?;
    if !code.truthy()? {
        code = v.optional(c"error")?;
    }
    let code = clean(code)?;
    if matches(code, "^[A-Za-z0-9_.:-]{1,100}$")? {
        Ok(code)
    } else {
        text(v, fallback)
    }
}

#[napi]
pub fn commander_migration_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let out = defaulted_methods(
        p,
        &[
            ("chooseCommanderRuntime", 0, 1, selection::choose),
            ("commanderDirectoryValidity", 2, 3, selection::validity),
            ("createCommanderMigration", 0, 1, run::create),
            ("createCommanderMigrationState", 0, 0, state::create),
            ("isCommanderRecord", 2, 2, |p, a| {
                flag(p, typed(a[0], a[1])?)
            }),
        ],
    )?;
    out.set(c"COMMANDER_LABEL", text(p, LABEL)?)?;
    out.set(c"COMMANDER_TYPE", text(p, "commander")?)?;
    Ok(out.raw())
}
