//! Project a ticket's cross-process metadata. Host-local callbacks and cyclic
//! objects outside these admission fields must stay in the owning VM.
use crate::host_api::*;
use napi_derive::napi;

#[napi]
pub fn auth_ticket_reader(env: Env, anchor: Unknown<'_>) -> Result<sys::napi_value> {
    let anchor = L::new(&env, anchor);
    // The ticket callback is held beyond a gateway call. Bind only a WeakRef
    // to avoid keeping the auth runtime (and the ticket metadata) alive.
    let weak = anchor.global()?.get(c"WeakRef")?.construct(&[anchor])?;
    Ok(function(weak, "readAuthTicket", 2, 2, |weak, args| {
        let slots = call(weak, c"deref", &[])?.optional(c"slots")?;
        let key = args[1];
        let global = weak.global()?;
        if !slots.truthy()? || !call(global.get(c"Object")?, c"hasOwn", &[slots, key])?.truthy()? {
            return null(weak);
        }
        let value = slots.get_key(key)?;
        if !call(global.get(c"Reflect")?, c"deleteProperty", &[slots, key])?.truthy()? {
            return Err(weak.type_error("Cannot delete auth ticket slot"));
        }
        project(value)
    })?
    .raw())
}

#[napi]
pub fn auth_ticket_projection(env: Env, value: Unknown<'_>) -> Result<sys::napi_value> {
    Ok(project(L::new(&env, value))?.raw())
}

fn project(v: L<'_>) -> Result<L<'_>> {
    let projected = v.catch(|| {
        let object = v.global()?.get(c"Object")?;
        let out = fields(v, &[])?;
        for key in [
            c"machineId",
            c"machineGrantId",
            c"fleetSessionId",
            c"fleetDirectoryId",
            c"requestId",
            c"correlationId",
        ] {
            if call(object, c"hasOwn", &[v, text(v, key.to_str().unwrap())?])?.truthy()? {
                out.set(key, v.get(key)?)?;
            }
        }
        if call(object, c"hasOwn", &[v, text(v, "upstream")?])?.truthy()? {
            let upstream = v.get(c"upstream")?;
            let value = if upstream.nullish()? {
                upstream
            } else {
                let addresses = upstream.get(c"addresses")?;
                let addresses = if addresses.is_array()? {
                    let mapped = crate::host_methods::function(v, "address", 1, 1, |_, a| {
                        fields(
                            a[0],
                            &[
                                ("address", a[0].optional(c"address")?),
                                ("family", a[0].optional(c"family")?),
                            ],
                        )
                    })?;
                    call(addresses, c"map", &[mapped])?
                } else {
                    addresses
                };
                fields(
                    v,
                    &[("url", upstream.get(c"url")?), ("addresses", addresses)],
                )?
            };
            out.set(c"upstream", value)?;
        }
        call(v.global()?.get(c"JSON")?, c"stringify", &[out])
    })?;
    Ok(projected.unwrap_or(null(v)?))
}
