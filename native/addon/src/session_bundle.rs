//! Session bundle owner. Host ports supply Express, Node crypto/Buffer and
//! existing injectable services; all route policy and sequencing lives here.
use crate::event_push_ports::util::*;
use napi_derive::napi;
use std::ffi::CStr;
mod archive;
mod cipher;
mod collect;
mod files;
mod restore;
// Retain the actual V8 exception (including crypto's OpenSSL text), while
// clearing it before any subsequent native API calls.
fn attempt<'a, T>(
    p: L<'a>,
    run: impl FnOnce() -> Result<T>,
) -> Result<std::result::Result<T, L<'a>>> {
    match run() {
        Ok(value) => Ok(Ok(value)),
        Err(error) => Ok(Err(caught_value(p, error)?)),
    }
}
fn ports(p: L<'_>) -> Result<L<'_>> {
    p.get(c"ports")
}
fn deps(p: L<'_>) -> Result<L<'_>> {
    p.get(c"deps")
}
fn dep<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    deps(p)?.get(k)?.call_plain(a)
}
fn native<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(ports(p)?.get(c"addon")?, k, a)
}
fn env<'a>(p: L<'a>, k: &CStr, a: &[L<'a>]) -> Result<L<'a>> {
    call(p.get(c"handoff")?, k, a)
}
fn session(p: L<'_>) -> Result<L<'_>> {
    p.get(c"session")
}
fn payload(p: L<'_>) -> Result<L<'_>> {
    p.get(c"payload")
}
fn dir<'a>(p: L<'a>, id: L<'a>) -> Result<L<'a>> {
    get(deps(p)?.get(c"directories")?, id)
}
fn system(v: L<'_>) -> Result<bool> {
    Ok(v.get(c"type")?.is_string("aux")? || v.get(c"type")?.is_string("gateway")?)
}
fn trim(v: L<'_>) -> Result<L<'_>> {
    call(string(or(v, text(v, "")?)?)?, c"trim", &[])
}
fn reply<'a>(p: L<'a>, status: i32, b: L<'a>) -> Result<L<'a>> {
    send(p.get(c"res")?, Some(status), b)
}
fn bad<'a>(p: L<'a>, status: i32, message: &str) -> Result<L<'a>> {
    reply(p, status, fields(p, &[("error", text(p, message)?)])?)
}
fn fail<'a>(p: L<'a>, e: L<'a>, prefix: &str, status: i32) -> Result<L<'a>> {
    reply(
        p,
        status,
        fields(
            p,
            &[("error", cat(p, &[text(p, prefix)?, e.get(c"message")?])?)],
        )?,
    )
}
fn buf<'a>(p: L<'a>, value: L<'a>, encoding: &str) -> Result<L<'a>> {
    call(
        ports(p)?.get(c"Buffer")?,
        c"from",
        &[value, text(p, encoding)?],
    )
}
fn encoded<'a>(v: L<'a>, encoding: &str) -> Result<L<'a>> {
    call(v, c"toString", &[text(v, encoding)?])
}
fn zip_options(p: L<'_>) -> Result<L<'_>> {
    fields(
        p,
        &[
            ("maxEntries", num(p, 6000.)?),
            ("maxTotalBytes", num(p, 536870912.)?),
        ],
    )
}
fn event(p: L<'_>, zip: bool) -> Result<()> {
    let s = session(p)?;
    dep(
        p,
        c"appendEvent",
        &[
            s.get(c"dirId")?,
            text(p, "session_bundled")?,
            cat(
                p,
                &[
                    or(s.get(c"label")?, s.get(c"id")?)?,
                    text(
                        p,
                        if zip {
                            " → export (zip)"
                        } else {
                            " → export"
                        },
                    )?,
                ],
            )?,
            s.get(c"id")?,
        ],
    )?;
    Ok(())
}
fn export(p: L<'_>) -> Result<L<'_>> {
    let req = p.get(c"req")?;
    let q = req.get(c"query")?;
    let s = get(
        deps(p)?.get(c"persistedSessions")?,
        req.get(c"params")?.get(c"id")?,
    )?;
    if !s.truthy()? {
        return bad(p, 404, "session not found");
    }
    if system(s)? {
        return bad(p, 400, "system session cannot be bundled");
    }
    let pass = q.get(c"passphrase")?;
    if !pass.truthy()? || pass.get(c"length")?.number()? < 6. {
        return bad(
            p,
            400,
            "passphrase required (≥6 chars) — use ?passphrase=...",
        );
    }
    let p = copy(p, &[("session", s), ("passphrase", string(pass)?)])?;
    recover(async_result(p, || collect::run(p))?, p, |p, a| {
        fail(p, a[0], "bundle failed: ", 500)
    })
}
fn import(p: L<'_>) -> Result<L<'_>> {
    let zip = p.get(c"zip")?.truthy()?;
    let req = p.get(c"req")?;
    let b = if zip {
        req.get(c"query")?
    } else {
        or(req.get(c"body")?, obj(p)?)?
    };
    if zip {
        let body = req.get(c"body")?;
        if !call(ports(p)?.get(c"Buffer")?, c"isBuffer", &[body])?.truthy()?
            || length(body)? == 0
            || !native(p, c"handoffZipLooksLike", &[body])?.truthy()?
        {
            return bad(p,400,"body is not a zip bundle (POST the bundle.zip bytes with Content-Type: application/zip)");
        }
    }
    let pass = if zip {
        string(or(b.get(c"passphrase")?, text(p, "")?)?)?
    } else {
        b.get(c"passphrase")?
    };
    let id = if zip {
        string(or(b.get(c"dirId")?, text(p, "")?)?)?
    } else {
        b.get(c"dirId")?
    };
    let target = or(trim(b.get(c"targetSessionId")?)?, null(p)?)?;
    let e = b.get(c"envOnly")?;
    let env_only = if zip {
        e.is_string("1")? || e.is_string("true")?
    } else {
        e.is_true()? || e.equals(num(p, 1.)?)? || e.is_string("1")?
    };
    let p = copy(
        p,
        &[
            ("passphrase", pass),
            ("targetSessionId", target),
            ("envOnly", flag(p, env_only)?),
            ("labelOverride", or(trim(b.get(c"label")?)?, null(p)?)?),
            (
                "targetProviderId",
                or(b.get(c"targetProviderId")?, undef(p)?)?,
            ),
        ],
    )?;
    if !zip {
        for k in [c"salt", c"iv", c"ct", c"tag"] {
            if !b.get(k)?.truthy()? {
                return bad(p, 400, "missing bundle fields (salt/iv/ct/tag)");
            }
        }
        if !pass.truthy()? {
            return bad(p, 400, "passphrase required");
        }
    } else if length(pass)? < 6 {
        return bad(
            p,
            400,
            "passphrase required (≥6 chars) — use ?passphrase=...",
        );
    }
    if !id.truthy()? && !target.truthy()? && !env_only {
        return bad(
            p,
            400,
            if zip {
                "dirId required — or targetSessionId to merge into an existing session, or envOnly=1 to install just the environment layer"
            } else {
                "dirId required — or targetSessionId to merge into an existing session, or envOnly:true to install just the environment layer"
            },
        );
    }
    let d = if id.truthy()? { dir(p, id)? } else { null(p)? };
    if id.truthy()? && !d.truthy()? {
        return bad(p, 404, "target directory not found");
    }
    let frame = copy(p, &[("dir", d)])?;
    let parsed = async_result(frame, || {
        if zip {
            archive::decode(frame)
        } else {
            then(cipher::decrypt(frame, string(pass)?, b)?, frame, |_, a| {
                parse(encoded(a[0], "utf8")?)
            })
        }
    })?;
    // Only decoding errors use the invalid-bundle response. Restore failures
    // retain the persistence and route error handling of the original runtime.
    call(
        parsed,
        c"then",
        &[
            function(frame, "restoreBundle", 1, 1, |p, a| {
                let value = a[0];
                if !p.get(c"zip")?.truthy()?
                    && (!value.truthy()?
                        || !(value.get(c"v")?.equals(num(p, 1.)?)?
                            || value.get(c"v")?.equals(num(p, 2.)?)?)
                        || !value.get(c"sessionMeta")?.truthy()?)
                {
                    return bad(p, 400, "unsupported bundle version");
                }
                restore::run(copy(p, &[("payload", value)])?)
            })?,
            function(frame, "invalidBundle", 1, 1, |p, a| {
                let prefix = if p.get(c"zip")?.truthy()? {
                    "invalid zip bundle (wrong passphrase or corrupt archive): "
                } else {
                    "decrypt failed (wrong passphrase or corrupt bundle): "
                };
                fail(p, a[0], prefix, 400)
            })?,
        ],
    )
}
fn mount_kind<'a>(p: L<'a>, app: L<'a>, zip: bool) -> Result<L<'a>> {
    for (method, path) in [
        (
            c"get",
            if zip {
                "/api/sessions/:id/bundle.zip"
            } else {
                "/api/sessions/:id/bundle"
            },
        ),
        (
            c"post",
            if zip {
                "/api/sessions/import-zip"
            } else {
                "/api/sessions/import"
            },
        ),
    ] {
        let frame = copy(
            p,
            &[
                ("zip", flag(p, zip)?),
                ("exporting", flag(p, method == c"get")?),
            ],
        )?;
        let handler = dep(
            p,
            c"asyncHandler",
            &[function(frame, "bundleRoute", 2, 2, |p, a| {
                let p = copy(p, &[("req", a[0]), ("res", a[1])])?;
                async_result(p, || {
                    if p.get(c"exporting")?.truthy()? {
                        export(p)
                    } else {
                        import(p)
                    }
                })
            })?],
        )?;
        let mut args = vec![text(p, path)?];
        if zip && method == c"post" {
            args.push(ports(p)?.get(c"raw")?.call_plain(&[fields(
                p,
                &[
                    ("type", function(p, "anyType", 0, 0, |p, _| flag(p, true))?),
                    ("limit", text(p, "160mb")?),
                ],
            )?])?);
        }
        args.push(handler);
        call(app, method, &args)?;
    }
    undef(p)
}
fn create<'a>(ports: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let d = or(a[0], obj(ports)?)?;
    let folder = d.get(c"folderMemory")?;
    let d = if folder.undefined()? {
        d
    } else {
        copy(
            d,
            &[(
                "getFolderMemory",
                function(folder, "getFolderMemory", 0, 0, |folder, _| Ok(folder))?,
            )],
        )?
    };
    for (key, msg) in [
        (c"persistedSessions", "persistedSessions map is required"),
        (c"directories", "directories map is required"),
    ] {
        let v = d.get(key)?;
        if !v.truthy()? || !callable(v.get(c"get")?)? {
            return Err(d.type_error(&format!("[session-bundle] {msg}")));
        }
    }
    for key in [
        c"asyncHandler",
        c"appendEvent",
        c"createSessionRecord",
        c"loadChatHistory",
        c"replaceHistory",
        c"mergeHistory",
        c"getFolderMemory",
    ] {
        if !callable(d.get(key)?)? {
            return Err(d.type_error(&format!(
                "[session-bundle] {} must be a function",
                key.to_string_lossy()
            )));
        }
    }
    let h = ports.get(c"createHandoffEnvService")?.call_plain(&[copy(
        pick(d, &[c"agentsSkillsDir", c"maxSkillBytes", c"maxSkills"])?,
        &[("builtinRuleText", ports.get(c"builtinRuleText")?)],
    )?])?;
    let root = or(
        d.get(c"agentsSkillsDir")?,
        call(
            ports.get(c"path")?,
            c"join",
            &[
                call(ports.get(c"os")?, c"homedir", &[])?,
                text(d, ".agents")?,
                text(d, "skills")?,
            ],
        )?,
    )?;
    let p = fields(
        d,
        &[
            ("ports", ports),
            ("deps", spread(d)?),
            ("handoff", h),
            ("agentsSkillsDir", root),
        ],
    )?;
    methods(
        p,
        &[
            ("mountRoutes", 1, |p, a| {
                mount_kind(p, a[0], false)?;
                mount_kind(p, a[0], true)
            }),
            ("mountJsonRoutes", 1, |p, a| mount_kind(p, a[0], false)),
            ("mountBinaryRoutes", 1, |p, a| mount_kind(p, a[0], true)),
        ],
    )
}
#[napi]
pub fn session_bundle_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(methods(p, &[("createSessionBundleRoutes", 1, create)])?.raw())
}
