use crate::event_push_ports::util::*;
use napi_derive::napi;

#[napi]
pub fn host_seed_commander(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "seedCommander", 1, 1, |p, a| {
        let memory = p.get(c"getFolderMemory")?.call_plain(&[])?;
        call(memory, c"ensureShared", &[a[0].get(c"id")?])?;
        p.get(c"seed")?.call_plain(a)
    })?
    .raw())
}

#[napi]
pub fn host_provider_dispatcher_rotation(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "onTransportRotate", 1, 1, |p, a| {
        call(
            p.get(c"metrics")?,
            c"inc",
            &[text(p, "multicc_provider_dispatcher_rotations_total")?],
        )?;
        call(
            p.get(c"logger")?,
            c"warn",
            &[text(p, "provider_dispatcher_rotated")?, a[0]],
        )?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_retire_legacy_default_cli(env: Env, ports: Unknown<'_>) -> Result<()> {
    let p = L::new(&env, ports);
    let config = p.get(c"readEnvFile")?.call_plain(&[])?;
    if !config.get(c"DEFAULT_CLI")?.undefined()? {
        p.get(c"writeEnvFile")?
            .call_plain(&[fields(p, &[("DEFAULT_CLI", null(p)?)])?])?;
    }
    p.get(c"env")?.delete(c"DEFAULT_CLI")?;
    Ok(())
}

#[napi]
pub fn host_attribution_broadcaster(env: Env, broadcast: Unknown<'_>) -> Result<sys::napi_value> {
    let broadcast = L::new(&env, broadcast);
    Ok(
        function(broadcast, "onAttributionChanged", 2, 2, |broadcast, a| {
            let detail = a[1];
            let data = if object(detail)? && detail.truthy()? {
                spread(detail)?
            } else {
                obj(broadcast)?
            };
            data.define_key(
                text(broadcast, "type")?,
                text(broadcast, "task_attribution_updated")?,
            )?;
            broadcast.call_plain(&[a[0], data])
        })?
        .raw(),
    )
}

#[napi]
pub fn host_commandcode_login_status(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "getStatus", 0, 0, |p, _| {
        let env = spread(p.get(c"env")?)?;
        let options = fields(p, &[("source", text(p, "commandcode_login")?)])?;
        call(p.get(c"vault")?, c"applyEnvOverlay", &[env, options])?;
        p.get(c"readLogin")?
            .call_plain(&[fields(p, &[("env", env)])?])
    })?
    .raw())
}

#[napi]
pub fn host_usage_commit_broadcaster(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "afterUsageCommit", 2, 2, |p, a| {
        p.get(c"providerStats")?.call_plain(a)?;
        p.get(c"roleStats")?.call_plain(&a[..1])?;
        undef(p)
    })?
    .raw())
}

#[napi]
pub fn host_unattended_queue_ports(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    let withdraw = function(p, "withdrawQueued", 2, 2, |p, a| {
        let runtime = p.get(c"getSchedulerRuntime")?.call_plain(&[])?;
        if !runtime.truthy()? {
            return fields(
                p,
                &[
                    ("ok", flag(p, false)?),
                    ("code", text(p, "scheduler_unavailable")?),
                ],
            );
        }
        let options = fields(
            p,
            &[
                ("actor", text(p, "unattended")?),
                ("reason", text(p, "paused")?),
            ],
        )?;
        call(
            runtime.get(c"sessionScheduler")?,
            c"cancelQueued",
            &[a[0], a[1], options],
        )
    })?;
    let status = function(p, "getSchedulerStatus", 1, 1, |p, a| {
        let runtime = p.get(c"getSchedulerRuntime")?.call_plain(&[])?;
        if runtime.truthy()? {
            call(runtime.get(c"sessionScheduler")?, c"status", a)
        } else {
            null(p)
        }
    })?;
    let run_active = function(p, "isRunActive", 1, 1, |p, a| {
        let host = p.get(c"getWorkHost")?.call_plain(&[])?;
        flag(
            p,
            !host.nullish()? && call(host, c"isRunActive", a)?.is_true()?,
        )
    })?;
    let queued = function(p, "hasQueuedDeliveries", 1, 1, |p, a| {
        let host = p.get(c"getWorkHost")?.call_plain(&[])?;
        if host.truthy()? {
            call(host, c"hasQueuedDeliveries", a)
        } else {
            flag(p, false)
        }
    })?;
    let retry = function(p, "getRetryNotBefore", 1, 1, |p, a| {
        async_result(p, || {
            let session = call(p.get(c"records")?, c"get", a)?;
            if !session.truthy()? {
                return null(p);
            }
            let pending = p.catch(|| {
                let turn = p.get(c"getTurn")?.call_plain(&[])?;
                call(
                    turn.get(c"autoProviderRuntime")?,
                    c"retryNotBeforeAsync",
                    &[session],
                )
            })?;
            match pending {
                Some(job) => recover(job, p, |p, _| null(p)),
                None => null(p),
            }
        })
    })?;
    Ok(fields(
        p,
        &[
            ("withdrawQueued", withdraw),
            ("getSchedulerStatus", status),
            ("isRunActive", run_active),
            ("hasQueuedDeliveries", queued),
            ("getRetryNotBefore", retry),
        ],
    )?
    .raw())
}

#[napi]
pub fn host_start_orphan_scanner(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let p = L::new(&env, ports);
    Ok(function(p, "startOrphanScanner", 0, 0, |p, _| {
        let task_paths = function(p, "listTaskWorktreePaths", 0, 0, |p, _| {
            let board = p.get(c"getTaskBoard")?.call_plain(&[])?;
            let get_board = board.optional(c"getBoard")?;
            let jobs = if get_board.nullish()? {
                undef(p)?
            } else {
                get_board.call(board, &[])?.optional(c"tasks")?
            };
            let worktree = function(p, "", 1, 1, |_, a| a[0].optional(c"worktreePath"))?;
            call(values(or(jobs, obj(p)?)?)?, c"map", &[worktree])
        })?;
        let delete = p
            .get(c"env")?
            .get(c"MULTICC_WORKTREE_ORPHAN_DELETE")?
            .is_string("1")?;
        let input = fields(
            p,
            &[
                ("records", p.get(c"records")?),
                ("directories", p.get(c"directories")?),
                ("repoActor", p.get(c"repoActor")?),
                ("logger", p.get(c"logger")?),
                ("deleteOrphans", flag(p, delete)?),
                ("listTaskWorktreePaths", task_paths),
            ],
        )?;
        let api = p.get(c"getScannerApi")?.call_plain(&[])?;
        let scanner = call(api, c"createWorktreeOrphanScanner", &[input])?;
        p.get(c"setScanner")?.call_plain(&[scanner])?;
        call(scanner, c"start", &[])?;
        undef(p)
    })?
    .raw())
}
