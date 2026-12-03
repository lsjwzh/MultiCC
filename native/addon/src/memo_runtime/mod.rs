//! Memo service composition. Node supplies the filesystem, Git subprocess and
//! live turn engine. The service owns migration, error mapping and turn order.
mod migration;
use crate::{
    event_push_ports::util::*,
    memo_controller::{LEGACY_PROJECT_MEMO_FILENAME, MEMO_FILENAME, MEMO_MAX_BYTES},
};
use napi_derive::napi;

fn create_files<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let fs = with_default(default_object(a[0])?.get(c"fsImpl")?, p.get(c"fs")?)?;
    call(
        p.get(c"addon")?,
        c"memoFilePort",
        &[fs, p.get(c"counter")?, p.get(c"pid")?],
    )
}

fn controller<'a>(p: L<'a>, opts: L<'a>) -> Result<L<'a>> {
    let ports = copy(
        opts,
        &[
            (
                "pathPort",
                with_default(opts.get(c"pathPort")?, p.get(c"path")?)?,
            ),
            ("DomainError", p.get(c"DomainError")?),
            ("InfrastructureError", p.get(c"InfrastructureError")?),
        ],
    )?;
    let raw = call(p.get(c"addon")?, c"memoController", &[ports])?;
    let owner = fields(p, &[("raw", raw), ("runtime", ports.get(c"runtime")?)])?;
    defaulted_methods(
        owner,
        &[
            ("read", 0, 1, |p, a| {
                call(
                    p.get(c"raw")?,
                    c"read",
                    &[default_object(a[0])?.get(c"directoryId")?],
                )
            }),
            ("write", 0, 1, |p, a| {
                let opts = default_object(a[0])?;
                call(
                    p.get(c"raw")?,
                    c"write",
                    &[opts.get(c"directoryId")?, opts.get(c"text")?],
                )
            }),
            ("send", 0, 1, |p, a| {
                async_result(p, || {
                    let opts = default_object(a[0])?;
                    let raw = p.get(c"raw")?;
                    let args = call(
                        raw,
                        c"prepareSend",
                        &[
                            opts.get(c"directoryId")?,
                            opts.get(c"text")?,
                            opts.get(c"sessionId")?,
                        ],
                    )?;
                    let id = args.get(c"sessionId")?;
                    let pending = async_result(p, || {
                        call(
                            p.get(c"runtime")?,
                            c"runTurn",
                            &[id, args.get(c"text")?, obj(p)?],
                        )
                    })?;
                    let state = fields(p, &[("id", id), ("raw", raw)])?;
                    let ok = function(state, "started", 1, 1, |s, a| {
                        call(s.get(c"raw")?, c"finishSend", &[s.get(c"id")?, a[0]])
                    })?;
                    let fail = function(state, "failed", 1, 1, |s, a| {
                        call(
                            s.get(c"raw")?,
                            c"finishSend",
                            &[s.get(c"id")?, flag(s, false)?, a[0]],
                        )
                    })?;
                    call(pending, c"then", &[ok, fail])
                })
            }),
        ],
    )?
    .freeze()
}

fn module<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = spread(default_object(a[0])?)?;
    if !opts.get(c"files")?.truthy()? {
        opts.set(c"files", create_files(p, &mut [undef(p)?])?)?;
    }
    let owner = fields(p, &[("opts", opts), ("ports", p)])?;
    let migrate = function(owner, "migrateLegacy", 0, 0, |s, _| {
        let opts = s.get(c"opts")?;
        let dirs = opts.get(c"directories")?;
        let list = if callable(dirs.optional(c"list")?)? {
            call(dirs, c"list", &[])?
        } else {
            array(s)?
        };
        migration::start(
            s.get(c"ports")?,
            &mut [copy(opts, &[("directories", list)])?],
        )
    })?;
    fields(
        p,
        &[
            ("controller", controller(p, opts)?),
            ("migrateLegacy", migrate),
        ],
    )?
    .freeze()
}

fn host_module<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let host = a[0];
    let directories = methods(
        host.get(c"directories")?,
        &[
            ("get", 1, |table, a| call(table, c"get", a)),
            ("list", 0, |table, _| list(call(table, c"values", &[])?)),
        ],
    )?;
    let runtime = methods(
        host,
        &[
            ("getChatSession", 1, |host, a| {
                call(host.get(c"chatSessions")?, c"get", a)
            }),
            ("runTurn", 3, |host, a| {
                let engine = host.get(c"getChatTurnEngine")?.call_plain(&[])?;
                call(engine, c"admitChatWork", a)
            }),
        ],
    )?;
    let log = function(host.get(c"logger")?, "log", 1, 1, |logger, a| {
        call(logger, c"log", a)
    })?;
    let opts = fields(
        p,
        &[
            ("directories", directories),
            ("sessions", host.get(c"records")?),
            ("runtime", runtime),
            ("files", host.get(c"files")?),
            ("memoRoot", host.get(c"memoRoot")?),
            ("log", log),
        ],
    )?;
    module(p, &mut [opts])
}

#[napi]
pub fn memo_runtime_api(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    p.set(c"counter", fields(p, &[("next", num(p, 0.)?)])?)?;
    let api = defaulted_methods(
        p,
        &[
            ("createMemoModule", 0, 1, module),
            ("createHostMemoModule", 1, 1, host_module),
            ("createMemoController", 0, 1, |p, a| {
                controller(p, default_object(a[0])?)
            }),
            ("createMemoFilePort", 0, 1, create_files),
            ("createGitTrackPort", 0, 1, migration::git_port),
            ("migrateProjectMemos", 0, 1, migration::start),
        ],
    )?;
    api.set(c"MEMO_FILENAME", text(p, MEMO_FILENAME)?)?;
    api.set(
        c"LEGACY_PROJECT_MEMO_FILENAME",
        text(p, LEGACY_PROJECT_MEMO_FILENAME)?,
    )?;
    api.set(c"MEMO_MAX_BYTES", num(p, MEMO_MAX_BYTES.into())?)?;
    Ok(api.raw())
}
