use super::*;

pub(in super::super) fn create_scanner<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let options = default_object(a[0])?;
    let records = options.get(c"records")?;
    let dirs = options.get(c"directories")?;
    let actor = options.get(c"repoActor")?;
    let logger = option(options, c"logger", || p.global()?.get(c"console"))?;
    let time = option(options, c"now", || clock(p))?;
    let delete = option(options, c"deleteOrphans", || flag(p, false))?;
    let timeout = option(options, c"setTimeoutFn", || p.global()?.get(c"setTimeout"))?;
    let interval = option(options, c"setIntervalFn", || {
        p.global()?.get(c"setInterval")
    })?;
    let timeout_ms = option(options, c"startupDelayMs", || num(p, 45000.))?;
    let interval_ms = option(options, c"intervalMs", || num(p, 86400000.))?;
    let task_paths = option(options, c"listTaskWorktreePaths", || {
        function(p, "", 0, 0, |p, _| array(p))
    })?;
    let canon = function(p, "canon", 1, 1, |p, a| {
        if let Some(path) = p.catch(|| call(require(p, "node:fs")?, c"realpathSync", a))? {
            return Ok(path);
        }
        call(require(p, "node:path")?, c"normalize", a)
    })?;
    let ctx = state(
        p,
        &[
            ("directories", dirs),
            ("actor", actor),
            ("logger", logger),
            ("delete", delete),
            ("canon", canon),
        ],
    )?;
    let collect = function(ctx, "collect", 2, 2, |p, a| {
        async_result(p, || {
            let scan = state(
                p,
                &[
                    ("scanner", p),
                    ("claimed", a[0]),
                    ("finish", a[1]),
                    ("rows", array(p)?),
                    ("iterator", call(p.get(c"directories")?, c"values", &[])?),
                ],
            )?;
            next_directory(scan)
        })
    })?;
    let clear = function(p, "clear", 1, 1, |p, a| {
        apply(p.global()?.get(c"clearTimeout")?, a)
    })?;
    let stamp = function(time, "stamp", 0, 0, |time, _| iso(apply(time, &[])?))?;
    let warn = function(logger, "warn", 2, 2, |logger, a| {
        optional_call(logger, c"warn", a)
    })?;
    let tick = function(p, "tick", 1, 1, |_, a| {
        function(a[0], "", 0, 0, |scan, _| {
            call(
                apply(scan, &[])?,
                c"catch",
                &[function(scan, "", 0, 0, no_op)?],
            )?;
            undef(scan)
        })
    })?;
    call(
        native(p)?,
        c"worktreeOrphanScanner",
        &[fields(
            p,
            &[
                ("records", records),
                ("directories", dirs),
                ("repoActor", actor),
                ("deleteOrphans", delete),
                ("listTaskWorktreePaths", task_paths),
                ("canon", canon),
                ("collect", collect),
                ("setTimeoutFn", timeout),
                ("setIntervalFn", interval),
                ("startupDelayMs", timeout_ms),
                ("intervalMs", interval_ms),
                ("clear", clear),
                ("stamp", stamp),
                ("warn", warn),
                ("tick", tick),
            ],
        )?],
    )
}

fn next_directory(scan: L<'_>) -> Result<L<'_>> {
    let scanner = scan.get(c"scanner")?;
    let iterator = scan.get(c"iterator")?;
    loop {
        let item = call(iterator, c"next", &[])?;
        if item.get(c"done")?.truthy()? {
            if scanner.get(c"delete")?.truthy()? {
                let remove = state(scan, &[("scan", scan), ("index", num(scan, 0.)?)])?;
                return next_removal(remove);
            }
            return apply(scan.get(c"finish")?, &[scan.get(c"rows")?]);
        }
        let dir = item.get(c"value")?;
        if !dir.optional(c"path")?.truthy()? {
            continue;
        }
        let ctx = state(scan, &[("scan", scan), ("dir", dir)])?;
        let job = async_result(ctx, || scan_directory(ctx))?;
        let handled = recover(job, ctx, |ctx, a| {
            let logger = ctx.get(c"scan")?.get(c"scanner")?.get(c"logger")?;
            optional_call(
                logger,
                c"warn",
                &[
                    text(ctx, "worktree_orphan_scan_failed")?,
                    fields(
                        ctx,
                        &[
                            ("dirId", ctx.get(c"dir")?.get(c"id")?),
                            (
                                "code",
                                or(a[0].optional(c"code")?, text(ctx, "scan_failed")?)?,
                            ),
                        ],
                    )?,
                ],
            )?;
            array(ctx)
        })?;
        return then(handled, scan, |scan, a| {
            let rows = scan.get(c"rows")?;
            a[0].for_each(|row| push(rows, row))?;
            next_directory(scan)
        });
    }
}

fn scan_directory(ctx: L<'_>) -> Result<L<'_>> {
    let scan = ctx.get(c"scan")?;
    let scanner = scan.get(c"scanner")?;
    let dir = ctx.get(c"dir")?;
    let path = dir.get(c"path")?;
    let canon = scanner.get(c"canon")?;
    let root = join_path(
        ctx,
        &[apply(canon, &[path])?, text(ctx, ".multicc-worktrees")?],
    )?;
    let root = cat(ctx, &[root, require(ctx, "node:path")?.get(c"sep")?])?;
    let job = state(
        ctx,
        &[
            ("dir", dir),
            ("root", root),
            ("canon", canon),
            ("claimed", scan.get(c"claimed")?),
        ],
    )?;
    let run = function(job, "", 1, 1, |p, a| {
        async_result(p, || {
            let dir = p.get(c"dir")?;
            let git = a[0].get(c"execGit")?;
            let ctx = state(
                p,
                &[
                    ("query", p),
                    ("git", git),
                    ("rows", array(p)?),
                    ("index", num(p, 0.)?),
                ],
            )?;
            then(
                apply(
                    git,
                    &[
                        dir.get(c"path")?,
                        strings(p, &["worktree", "list", "--porcelain"])?,
                    ],
                )?,
                ctx,
                |p, a| {
                    let list = call(
                        native(p)?,
                        c"parseOrphanWorktrees",
                        &[string(or(a[0], text(p, "")?)?)?],
                    )?;
                    p.set(c"list", list)?;
                    next_worktree(p)
                },
            )
        })
    })?;
    call(
        scanner.get(c"actor")?,
        c"run",
        &[dir.get(c"path")?, text(ctx, "worktree-orphan-scan")?, run],
    )
}

fn next_worktree(p: L<'_>) -> Result<L<'_>> {
    let list = p.get(c"list")?;
    let ctx = p.get(c"query")?;
    let dir = ctx.get(c"dir")?;
    let native = native(p)?;
    for index in (p.get(c"index")?.number()? as u32)..length(list)? {
        let entry = list.element(index)?;
        if !call(
            native,
            c"orphanCandidates",
            &[
                entry,
                ctx.get(c"root")?,
                ctx.get(c"claimed")?,
                ctx.get(c"canon")?,
            ],
        )?
        .truthy()?
        {
            continue;
        }
        p.set(c"index", num(p, f64::from(index + 1))?)?;
        let path = entry.get(c"path")?;
        let git = p.get(c"git")?;
        let range = cat(
            p,
            &[
                or(dir.get(c"baseBranch")?, text(p, "main")?)?,
                text(p, "..HEAD")?,
            ],
        )?;
        let args = array_of(p, &[text(p, "rev-list")?, text(p, "--count")?, range])?;
        let ahead = recover(apply(git, &[path, args])?, p, |p, _| text(p, "0"))?;
        let row = state(p, &[("query", p), ("entry", entry), ("path", path)])?;
        return then(ahead, row, |row, a| {
            let p = row.get(c"query")?;
            let path = row.get(c"path")?;
            let count = a[0].explicit_number()?;
            row.set(
                c"ahead",
                num(
                    p,
                    if count.is_nan() || count == 0. {
                        0.
                    } else {
                        count
                    },
                )?,
            )?;
            let dirty = apply(
                p.get(c"git")?,
                &[path, strings(p, &["status", "--porcelain"])?],
            )?;
            then(recover(dirty, p, |p, _| text(p, ""))?, row, |row, a| {
                let p = row.get(c"query")?;
                let dir = p.get(c"query")?.get(c"dir")?;
                push(
                    p.get(c"rows")?,
                    fields(
                        p,
                        &[
                            ("dirId", dir.get(c"id")?),
                            ("path", row.get(c"path")?),
                            ("branch", row.get(c"entry")?.get(c"branch")?),
                            ("ahead", row.get(c"ahead")?),
                            ("dirty", flag(p, a[0].truthy()?)?),
                            ("removed", flag(p, false)?),
                        ],
                    )?,
                )?;
                next_worktree(p)
            })
        });
    }
    p.get(c"rows")
}

fn next_removal(p: L<'_>) -> Result<L<'_>> {
    let scan = p.get(c"scan")?;
    let scanner = scan.get(c"scanner")?;
    let rows = scan.get(c"rows")?;
    let native = native(p)?;
    for index in (p.get(c"index")?.number()? as u32)..length(rows)? {
        let row = rows.element(index)?;
        if !call(
            native,
            c"orphanRemovable",
            &[row.get(c"dirty")?, row.get(c"ahead")?],
        )?
        .truthy()?
        {
            continue;
        }
        let dir = call(scanner.get(c"directories")?, c"get", &[row.get(c"dirId")?])?;
        if !dir.truthy()? {
            continue;
        }
        p.set(c"index", num(p, f64::from(index + 1))?)?;
        let path = dir.get(c"path")?;
        let args = fields(row, &[("repoPath", path), ("path", row.get(c"path")?)])?;
        let job = async_result(row, || {
            let bound = function(args, "", 1, 1, remove_worktree)?;
            call(
                scanner.get(c"actor")?,
                c"run",
                &[path, text(p, "worktree-orphan-remove")?, bound],
            )
        })?;
        let marked = then(job, row, |row, _| {
            row.set(c"removed", flag(row, true)?)?;
            undef(row)
        })?;
        let handled = recover(marked, row, |row, a| {
            row.set(
                c"removeError",
                or(a[0].optional(c"code")?, text(row, "remove_failed")?)?,
            )?;
            undef(row)
        })?;
        return then(handled, p, |p, _| next_removal(p));
    }
    apply(scan.get(c"finish")?, &[rows])
}

fn remove_worktree<'a>(job: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    async_result(job, || {
        let git = a[0].get(c"execGit")?;
        let args = array_of(
            job,
            &[
                text(job, "worktree")?,
                text(job, "remove")?,
                job.get(c"path")?,
            ],
        )?;
        let path = job.get(c"repoPath")?;
        let prune = fields(job, &[("git", git), ("path", path)])?;
        then(apply(git, &[path, args])?, prune, |p, _| {
            let job = apply(
                p.get(c"git")?,
                &[p.get(c"path")?, strings(p, &["worktree", "prune"])?],
            )?;
            recover(job, p, |p, _| text(p, ""))
        })
    })
}
