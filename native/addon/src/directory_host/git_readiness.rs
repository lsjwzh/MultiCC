//! Verify a directory before initializing or using its repository.
use crate::host_api::*;
use napi_derive::napi;
use std::ffi::CStr;

fn port<'a>(p: L<'a>, name: &CStr, args: &[L<'a>]) -> Result<L<'a>> {
    p.get(c"ports")?.get(name)?.call_plain(args)
}

fn path(p: L<'_>) -> Result<L<'_>> {
    p.get(c"dir")?.get(c"path")
}

fn ok(p: L<'_>) -> Result<L<'_>> {
    fields(p, &[("ok", flag(p, true)?)])
}

fn refusal<'a>(p: L<'a>, reason: L<'a>) -> Result<L<'a>> {
    fields(p, &[("ok", flag(p, false)?), ("reason", reason)])
}

fn prefix<'a>(p: L<'a>, prefix: &str, value: L<'a>) -> Result<L<'a>> {
    call(text(p, prefix)?, c"concat", &[value])
}

fn git<'a>(p: L<'a>, args: &[&str]) -> Result<L<'a>> {
    let args = p.from_value(&V::Array(args.iter().map(|&arg| V::from(arg)).collect()))?;
    port(p, c"gitRun", &[path(p)?, args])
}

fn store_branch<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let dir = p.get(c"dir")?;
    dir.assign(c"baseBranch", a[0])?;
    dir.assign(c"gitInitialized", flag(p, true)?)?;
    call(p.get(c"ready")?, c"add", &[dir.get(c"id")?])?;
    ok(p)
}

fn base_branch<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(port(p, c"gitBaseBranch", &[path(p)?])?, p, store_branch)
}

fn first_commit<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].truthy()? {
        return base_branch(p, a);
    }
    let stage = recover(async_result(p, || git(p, &["add", "-A"]))?, p, |p, _| {
        undef(p)
    })?;
    then(stage, p, |p, _| {
        then(
            git(
                p,
                &[
                    "commit",
                    "--allow-empty",
                    "-m",
                    "chore: initialize repository",
                ],
            )?,
            p,
            base_branch,
        )
    })
}

fn exclude_worktrees<'a>(p: L<'a>, _: &mut [L<'a>]) -> Result<L<'a>> {
    then(port(p, c"gitEnsureExcluded", &[path(p)?])?, p, |p, _| {
        then(port(p, c"gitHasCommit", &[path(p)?])?, p, first_commit)
    })
}

fn ensure_repo<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if a[0].truthy()? {
        return exclude_worktrees(p, a);
    }
    call(
        p.get(c"ports")?.get(c"logger")?,
        c"log",
        &[prefix(p, "[multicc] git init: ", path(p)?)?],
    )?;
    then(git(p, &["init"])?, p, exclude_worktrees)
}

fn check_suitability<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    if !a[0].get(c"ok")?.truthy()? {
        return refusal(p, prefix(p, "unsuitable: ", a[0].get(c"reason")?)?);
    }
    then(port(p, c"gitIsRepo", &[path(p)?])?, p, ensure_repo)
}

fn git_failure<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let err = a[0];
    if err.optional(c"code")?.is_string("GIT_PERMISSION_DENIED")? {
        let denied = err.get(c"path")?;
        let denied = if denied.truthy()? { denied } else { path(p)? };
        return refusal(p, prefix(p, "permission-denied: ", denied)?);
    }
    refusal(p, prefix(p, "git-error: ", err.get(c"message")?)?)
}

fn ensure<'a>(owner: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(owner, || {
        let dir = a[0];
        let ready = owner.get(c"ready")?;
        if call(ready, c"has", &[dir.get(c"id")?])?.truthy()? {
            return ok(owner);
        }
        let p = fields(
            owner,
            &[
                ("ports", owner.get(c"ports")?),
                ("ready", ready),
                ("dir", dir),
            ],
        )?;
        if port(p, c"isHomeOrAbove", &[path(p)?])?.truthy()? {
            return refusal(p, text(p, "home-or-above")?);
        }
        if !port(p, c"existsSync", &[path(p)?])?.truthy()? {
            return refusal(p, text(p, "path-missing")?);
        }
        if port(p, c"directoryWriteDenied", &[path(p)?])?.truthy()? {
            return refusal(p, prefix(p, "permission-denied: ", path(p)?)?);
        }
        let work = async_result(p, || {
            then(
                port(p, c"dirSuitability", &[path(p)?])?,
                p,
                check_suitability,
            )
        })?;
        recover(work, p, git_failure)
    })
}

#[napi]
pub fn directory_git_readiness(env: Env, ports: Unknown<'_>) -> Result<sys::napi_value> {
    let ports = L::new(&env, ports);
    let ready = ports.global()?.get(c"Set")?.construct(&[])?;
    let owner = fields(ports, &[("ports", ports), ("ready", ready)])?;
    Ok(methods(
        owner,
        &[
            ("ensureDirGitReady", 1, ensure),
            ("unmarkReady", 1, |owner, a| {
                call(owner.get(c"ready")?, c"delete", &[a[0]])?;
                undef(owner)
            }),
        ],
    )?
    .raw())
}
