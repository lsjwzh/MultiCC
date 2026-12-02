//! Native replacements for Batch 38 backend utility modules:
//! - `src/workspace/inventory.js`
//! - `src/classify/history-backtest.js`
//! - `src/macos-agent-build.js`
//! - `src/host-battery.js`
//! - `src/ios-ota.js`
//! - `src/git/queue.js`
//! - `src/http/error-presenter.js`
//! - `src/upload-middleware.js`
use super::*;
use std::collections::{BTreeSet, HashMap, HashSet};

fn js_freeze<'a>(v: L<'a>) -> Result<L<'a>> {
    call(v.global()?.get(c"Object")?, c"freeze", &[v])
}

fn js_has_own(obj: L<'_>, key: L<'_>) -> Result<bool> {
    call(obj.global()?.get(c"Object")?, c"hasOwn", &[obj, key])?.truthy()
}

fn js_string<'a>(p: L<'a>, v: L<'a>) -> Result<L<'a>> {
    p.global()?.get(c"String")?.call_plain(&[v])
}

// ── 1. workspace/inventory.js ───────────────────────────────────────────────

fn extract_values<'a>(p: L<'a>, v: L<'a>) -> Result<Vec<L<'a>>> {
    let mut out = Vec::new();
    let map_ctor = p.global()?.get(c"Map")?;
    if v.instance_of(map_ctor)? {
        let iter = call(v, c"values", &[])?;
        iter.for_each(|item| {
            out.push(item);
            Ok(())
        })?;
        return Ok(out);
    }
    if v.is_array()? {
        v.for_each(|item| {
            out.push(item);
            Ok(())
        })?;
        return Ok(out);
    }
    if v.truthy()? && matches!(v.kind()?, sys::ValueType::napi_object) {
        let vals = call(p.global()?.get(c"Object")?, c"values", &[v])?;
        vals.for_each(|item| {
            out.push(item);
            Ok(())
        })?;
    }
    Ok(out)
}

fn normalize_absolute_path(path_mod: L<'_>, v: L<'_>) -> Result<Option<String>> {
    if v.kind()? != sys::ValueType::napi_string {
        return Ok(None);
    }
    if !call(path_mod, c"isAbsolute", &[v])?.truthy()? {
        return Ok(None);
    }
    Ok(Some(fold_string(call(path_mod, c"normalize", &[v])?)?))
}

fn distinct_sorted(items: &[String]) -> Vec<String> {
    let set: BTreeSet<&str> = items
        .iter()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .collect();
    set.into_iter().map(str::to_string).collect()
}

struct WorkspaceGroup {
    candidate_id: String,
    path: String,
    session_ids: Vec<String>,
    task_ids: Vec<String>,
    directory_ids: Vec<String>,
    branches: Vec<String>,
    repositories: Vec<String>,
    declared_paths: Vec<String>,
    reasons: Vec<String>,
}

fn inventory_workspaces_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let input = default_object(a[0])?;
    let sessions_val = {
        let v = input.get(c"sessions")?;
        if v.undefined()? {
            array(p)?
        } else {
            v
        }
    };
    let directories_val = {
        let v = input.get(c"directories")?;
        if v.undefined()? {
            array(p)?
        } else {
            v
        }
    };
    let observations = {
        let v = input.get(c"observations")?;
        if v.undefined()? {
            fields(p, &[])?
        } else {
            v
        }
    };

    let path_mod = require(p, "node:path")?;
    let vocab = binding(p)?.get(c"classifyVocab")?;
    let is_processing = vocab.get(c"isProcessingLetter")?;
    let is_parked = vocab.get(c"isParkedLetter")?;

    let rows = extract_values(p, sessions_val)?;
    let dir_rows = extract_values(p, directories_val)?;
    let mut directory_ids: HashSet<String> = HashSet::new();
    for d in dir_rows {
        if !d.nullish()? {
            let id = d.get(c"id")?;
            if id.kind()? == sys::ValueType::napi_string {
                directory_ids.insert(fold_string(id)?);
            }
        }
    }

    let mut by_id_order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, L<'a>> = HashMap::new();
    let issues_arr = array(p)?;

    for row in rows {
        let id_val = if row.nullish()? {
            undef(p)?
        } else {
            row.get(c"id")?
        };
        if id_val.kind()? != sys::ValueType::napi_string || !id_val.truthy()? {
            call(
                issues_arr,
                c"push",
                &[fields(p, &[("code", text(p, "session_id_missing")?)])?],
            )?;
            continue;
        }
        let id = fold_string(id_val)?;
        if by_id.contains_key(&id) {
            call(
                issues_arr,
                c"push",
                &[fields(
                    p,
                    &[
                        ("sessionId", text(p, &id)?),
                        ("code", text(p, "session_id_duplicate")?),
                    ],
                )?],
            )?;
        } else {
            by_id_order.push(id.clone());
            by_id.insert(id, row);
        }
    }

    let mut groups: HashMap<String, WorkspaceGroup> = HashMap::new();
    let unallocated_arr = array(p)?;

    for row_id in &by_id_order {
        let row = by_id[row_id];
        let mut seen: HashSet<String> = HashSet::new();
        let mut owner = row;
        let mut owner_id = row_id.clone();
        let mut resolve_error: Option<&'static str> = None;
        loop {
            let next_id_val = owner.get(c"workspaceOwnerSessionId")?;
            if !next_id_val.truthy()? {
                break;
            }
            if seen.contains(&owner_id) {
                resolve_error = Some("owner_cycle");
                owner = row;
                break;
            }
            seen.insert(owner_id.clone());
            let next_id = fold_string(next_id_val)?;
            match by_id.get(&next_id) {
                Some(&next_row) => {
                    owner = next_row;
                    owner_id = next_id;
                }
                None => {
                    resolve_error = Some("owner_missing");
                    owner = row;
                    break;
                }
            }
        }

        let mut reasons: Vec<String> = Vec::new();
        if let Some(err) = resolve_error {
            reasons.push(err.to_string());
        }
        let retired = row.get(c"retiredWorktrees")?;
        if !retired.nullish()? && retired.get(c"length")?.truthy()? {
            reasons.push("retired_workspaces_uninspected".to_string());
        }
        let row_dir_val = row.get(c"dirId")?;
        let row_dir = if row_dir_val.kind()? == sys::ValueType::napi_string {
            Some(fold_string(row_dir_val)?)
        } else {
            None
        };
        if !row_dir
            .as_deref()
            .is_some_and(|d| directory_ids.contains(d))
        {
            reasons.push("directory_missing".to_string());
        }
        let owner_dir_val = owner.get(c"dirId")?;
        if !row_dir_val.equals(owner_dir_val)? {
            reasons.push("owner_directory_mismatch".to_string());
        }

        let row_wt = row.get(c"worktreePath")?;
        let owner_wt = owner.get(c"worktreePath")?;
        let declared = if row_wt.truthy()? { row_wt } else { owner_wt };
        let declared_path = normalize_absolute_path(path_mod, declared)?;
        if declared.truthy()? && declared_path.is_none() {
            reasons.push("path_not_absolute".to_string());
        }
        if row_wt.truthy()? && owner_wt.truthy()? {
            let p1 = normalize_absolute_path(path_mod, row_wt)?;
            let p2 = normalize_absolute_path(path_mod, owner_wt)?;
            if p1 != p2 {
                reasons.push("owner_path_mismatch".to_string());
            }
        }

        let task_bound = row.get(c"taskBoundTaskId")?;
        let row_branch = row.get(c"branch")?;
        let owner_branch = owner.get(c"branch")?;

        let Some(declared_path_str) = declared_path else {
            let unresolved = !reasons.is_empty()
                || declared.truthy()?
                || row_branch.truthy()?
                || owner_branch.truthy()?;
            let state_str = if unresolved {
                "unresolved"
            } else {
                "no_declared_worktree"
            };
            let task_id_val = if task_bound.truthy()? {
                task_bound
            } else {
                null(p)?
            };
            let reasons_js = array(p)?;
            for code in &reasons {
                let c_txt = text(p, code)?;
                call(reasons_js, c"push", &[c_txt])?;
                call(
                    issues_arr,
                    c"push",
                    &[fields(
                        p,
                        &[("sessionId", text(p, row_id)?), ("code", c_txt)],
                    )?],
                )?;
            }
            call(
                unallocated_arr,
                c"push",
                &[fields(
                    p,
                    &[
                        ("sessionId", text(p, row_id)?),
                        ("taskId", task_id_val),
                        ("reasons", reasons_js),
                        ("state", text(p, state_str)?),
                    ],
                )?],
            )?;
            continue;
        };

        let decl_js = text(p, &declared_path_str)?;
        let observed = if !observations.nullish()? && js_has_own(observations, decl_js)? {
            observations.get_key(decl_js)?
        } else {
            null(p)?
        };
        let obs_canon = if !observed.nullish()? {
            normalize_absolute_path(path_mod, observed.get(c"canonicalPath")?)?
        } else {
            None
        };
        let canonical_path = obs_canon
            .clone()
            .unwrap_or_else(|| declared_path_str.clone());

        if !groups.contains_key(&canonical_path) {
            let crypto = require(p, "node:crypto")?;
            let hash = call(crypto, c"createHash", &[text(p, "sha256")?])?;
            call(hash, c"update", &[text(p, &canonical_path)?])?;
            let hex = fold_string(call(hash, c"digest", &[text(p, "hex")?])?)?;
            groups.insert(
                canonical_path.clone(),
                WorkspaceGroup {
                    candidate_id: format!("inventory-{}", &hex[..24]),
                    path: canonical_path.clone(),
                    session_ids: Vec::new(),
                    task_ids: Vec::new(),
                    directory_ids: Vec::new(),
                    branches: Vec::new(),
                    repositories: Vec::new(),
                    declared_paths: Vec::new(),
                    reasons: vec!["not_adopted".into(), "writers_unverified".into()],
                },
            );
        }
        let group = groups.get_mut(&canonical_path).unwrap();

        group.session_ids.push(row_id.clone());
        if task_bound.truthy()? && task_bound.kind()? == sys::ValueType::napi_string {
            group.task_ids.push(fold_string(task_bound)?);
        }
        if let Some(d) = row_dir {
            group.directory_ids.push(d);
        }
        for br in [row_branch, owner_branch] {
            if br.truthy()? && br.kind()? == sys::ValueType::napi_string {
                group.branches.push(fold_string(br)?);
            }
        }
        if !observed.nullish()? {
            let obs_br = observed.get(c"branch")?;
            if obs_br.truthy()? && obs_br.kind()? == sys::ValueType::napi_string {
                group.branches.push(fold_string(obs_br)?);
            }
        }
        group.declared_paths.push(declared_path_str);
        let obs_git_common = if !observed.nullish()? {
            normalize_absolute_path(path_mod, observed.get(c"gitCommonDir")?)?
        } else {
            None
        };
        if let Some(ref repo) = obs_git_common {
            group.repositories.push(repo.clone());
        }
        group.reasons.extend(reasons);

        if !observed.truthy()? {
            group.reasons.push("filesystem_unverified".into());
        } else {
            let exists = observed.get(c"exists")?;
            if !exists.is_true()? {
                let is_false =
                    exists.kind()? == sys::ValueType::napi_boolean && !exists.is_true()?;
                group.reasons.push(if is_false {
                    "checkout_absent".into()
                } else {
                    "filesystem_unverified".into()
                });
            }
            if obs_canon.is_none() || obs_git_common.is_none() {
                group.reasons.push("git_identity_unverified".into());
            }
            let dirty = observed.get(c"dirty")?;
            let dirty_is_false =
                dirty.kind()? == sys::ValueType::napi_boolean && !dirty.is_true()?;
            if !dirty_is_false {
                group.reasons.push(if dirty.is_true()? {
                    "dirty".into()
                } else {
                    "dirty_unknown".into()
                });
            }
            let git_op = observed.get(c"gitOperation")?;
            let git_op_is_false =
                git_op.kind()? == sys::ValueType::napi_boolean && !git_op.is_true()?;
            if !git_op_is_false {
                group.reasons.push("git_operation_or_unknown".into());
            }
            if !observed.get(c"ignoredAccounted")?.is_true()? {
                group.reasons.push("ignored_files_unaccounted".into());
            }
        }

        let task_state = row.get(c"taskState")?;
        let classify_state = if task_state.nullish()? {
            undef(p)?
        } else {
            task_state.get(c"classifyState")?
        };
        let busy = row.get(c"isStreaming")?.truthy()?
            || row.get(c"running")?.truthy()?
            || row.get(c"hasProcess")?.truthy()?
            || row.get(c"kind")?.is_string("terminal")?
            || is_processing.call_plain(&[classify_state])?.truthy()?
            || is_parked.call_plain(&[classify_state])?.truthy()?;
        if busy {
            group.reasons.push("execution_dependency".into());
        }
    }

    let mut workspaces: Vec<WorkspaceGroup> = groups.into_values().collect();
    workspaces.sort_by(|a, b| a.path.cmp(&b.path));

    for group in &mut workspaces {
        group.session_ids = distinct_sorted(&group.session_ids);
        group.task_ids = distinct_sorted(&group.task_ids);
        group.directory_ids = distinct_sorted(&group.directory_ids);
        group.branches = distinct_sorted(&group.branches);
        group.repositories = distinct_sorted(&group.repositories);
        group.declared_paths = distinct_sorted(&group.declared_paths);
        if group.branches.len() > 1 {
            group.reasons.push("branch_conflict".into());
        }
        if group.repositories.len() > 1 {
            group.reasons.push("repository_conflict".into());
        }
        if group.directory_ids.len() > 1 {
            group.reasons.push("directory_conflict".into());
        }
        if group.repositories.is_empty() {
            group.reasons.push("repository_unknown".into());
        }
    }

    let mut branch_paths: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, group) in workspaces.iter().enumerate() {
        for repo in &group.repositories {
            for branch in &group.branches {
                branch_paths
                    .entry((repo.clone(), branch.clone()))
                    .or_default()
                    .push(idx);
            }
        }
    }
    for indices in branch_paths.values() {
        if indices.len() > 1 {
            for &idx in indices {
                workspaces[idx].reasons.push("branch_multiple_paths".into());
            }
        }
    }

    let workspaces_arr = array(p)?;
    for group in &mut workspaces {
        group.reasons = distinct_sorted(&group.reasons);
        let to_arr = |list: &[String]| -> Result<L<'a>> {
            let arr = array(p)?;
            for item in list {
                call(arr, c"push", &[text(p, item)?])?;
            }
            Ok(arr)
        };
        call(
            workspaces_arr,
            c"push",
            &[fields(
                p,
                &[
                    ("candidateId", text(p, &group.candidate_id)?),
                    ("path", text(p, &group.path)?),
                    ("sessionIds", to_arr(&group.session_ids)?),
                    ("taskIds", to_arr(&group.task_ids)?),
                    ("directoryIds", to_arr(&group.directory_ids)?),
                    ("branches", to_arr(&group.branches)?),
                    ("repositories", to_arr(&group.repositories)?),
                    ("declaredPaths", to_arr(&group.declared_paths)?),
                    ("reasons", to_arr(&group.reasons)?),
                    ("canAdopt", flag(p, false)?),
                    ("canReclaim", flag(p, false)?),
                ],
            )?],
        )?;
    }

    let counts = fields(
        p,
        &[
            ("sessions", num(p, by_id.len() as f64)?),
            ("workspaces", num(p, workspaces.len() as f64)?),
            ("unallocated", unallocated_arr.get(c"length")?),
            ("issues", issues_arr.get(c"length")?),
        ],
    )?;

    fields(
        p,
        &[
            ("schemaVersion", num(p, 1.0)?),
            ("mode", text(p, "read-only-preview")?),
            ("coverage", strings(p, &["declared-session-workspaces"])?),
            ("counts", counts),
            ("workspaces", workspaces_arr),
            ("unallocated", unallocated_arr),
            ("issues", issues_arr),
        ],
    )
}

pub(super) fn workspace_inventory<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[(
            "inventoryWorkspaces",
            function(p, "inventoryWorkspaces", 0, 1, inventory_workspaces_fn)?,
        )],
    )
}

// ── 2. classify/history-backtest.js ─────────────────────────────────────────

fn create_fake_aux_model_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let responses = if a[0].undefined()? {
        fields(p, &[])?
    } else {
        a[0]
    };
    let map_ctor = p.global()?.get(c"Map")?;
    let table = if responses.instance_of(map_ctor)? {
        responses
    } else {
        let entries = call(p.global()?.get(c"Object")?, c"entries", &[responses])?;
        map_ctor.construct(&[entries])?
    };
    let calls_arr = array(p)?;
    let ctx = state(p, &[("table", table), ("calls", calls_arr)])?;
    let complete = function(ctx, "complete", 0, 1, |ctx, a| {
        let req = if a[0].undefined()? {
            fields(ctx, &[])?
        } else {
            a[0]
        };
        let rctx = state(ctx, &[("ctx", ctx), ("req", req)])?;
        async_result(rctx, || {
            let ctx = rctx.get(c"ctx")?;
            let req = rctx.get(c"req")?;
            let cid_val = req.get(c"caseId")?;
            let cid = if cid_val.truthy()? {
                js_string(ctx, cid_val)?
            } else {
                text(ctx, "")?
            };
            let copy = fields(ctx, &[])?;
            copy.spread_from(req)?;
            call(ctx.get(c"calls")?, c"push", &[copy])?;
            let tbl = ctx.get(c"table")?;
            if !call(tbl, c"has", &[cid])?.truthy()? {
                let msg = format!("fake Aux response missing: {}", fold_string(cid)?);
                return Err(napi::Error::from_reason(msg));
            }
            let val = call(tbl, c"get", &[cid])?;
            fields(ctx, &[("text", js_string(ctx, val)?)])
        })
    })?;
    js_freeze(fields(p, &[("calls", calls_arr), ("complete", complete)])?)
}

fn run_history_backtest_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let cases = a[0];
    let model = a[1];
    let opts = default_object(a[2])?;
    let parse_fn = {
        let f = opts.get(c"parse")?;
        if f.undefined()? {
            binding(p)?
                .get(c"signalPorts")?
                .get(c"attribution")?
                .get(c"parseTaskAttribution")?
        } else {
            f
        }
    };
    let rctx = state(
        p,
        &[
            ("cases", cases),
            ("model", model),
            ("parse", parse_fn),
            ("results", array(p)?),
        ],
    )?;
    async_result(rctx, || {
        let cases = rctx.get(c"cases")?;
        let mut chain = resolved(undef(rctx)?)?;
        if cases.is_array()? {
            cases.for_each(|item| {
                let ictx = state(rctx, &[("rctx", rctx), ("item", item)])?;
                chain = then(chain, ictx, |ic, _| {
                    let rctx = ic.get(c"rctx")?;
                    let item = ic.get(c"item")?;
                    let req = fields(
                        ic,
                        &[
                            ("caseId", item.get(c"id")?),
                            (
                                "systemPrompt",
                                fallback(
                                    item.get(c"systemPrompt")?,
                                    V::String(String::new().into()),
                                )?,
                            ),
                            (
                                "prompt",
                                fallback(item.get(c"prompt")?, V::String(String::new().into()))?,
                            ),
                            (
                                "history",
                                if item.get(c"history")?.truthy()? {
                                    item.get(c"history")?
                                } else {
                                    array(ic)?
                                },
                            ),
                        ],
                    )?;
                    let job = call(rctx.get(c"model")?, c"complete", &[req])?;
                    then(job, ic, |ic, a| {
                        let response = a[0];
                        let rctx = ic.get(c"rctx")?;
                        let item = ic.get(c"item")?;
                        let fb = item.get(c"fallbackTaskId")?;
                        let allowed = item.get(c"allowedTaskIds")?;
                        let parse_opts = fields(
                            ic,
                            &[
                                ("fallbackTaskId", if fb.truthy()? { fb } else { null(ic)? }),
                                (
                                    "allowedTaskIds",
                                    if allowed.is_array()? {
                                        allowed
                                    } else {
                                        null(ic)?
                                    },
                                ),
                            ],
                        )?;
                        let actual = rctx
                            .get(c"parse")?
                            .call_plain(&[response.get(c"text")?, parse_opts])?;
                        let expected = {
                            let e = item.get(c"expected")?;
                            if e.truthy()? {
                                e
                            } else {
                                fields(ic, &[])?
                            }
                        };
                        let keys = call(ic.global()?.get(c"Object")?, c"keys", &[expected])?;
                        let mismatches = array(ic)?;
                        keys.for_each(|k| {
                            let ev = expected.get_key(k)?;
                            let av = actual.get_key(k)?;
                            if !av.equals(ev)? {
                                call(
                                    mismatches,
                                    c"push",
                                    &[fields(ic, &[("key", k), ("expected", ev), ("actual", av)])?],
                                )?;
                            }
                            Ok(())
                        })?;
                        let ok = mismatches.get(c"length")?.is_number(0.0)?;
                        call(
                            rctx.get(c"results")?,
                            c"push",
                            &[fields(
                                ic,
                                &[
                                    ("id", item.get(c"id")?),
                                    ("ok", flag(ic, ok)?),
                                    ("actual", actual),
                                    ("expected", expected),
                                    ("mismatches", mismatches),
                                ],
                            )?],
                        )?;
                        undef(ic)
                    })
                })?;
                Ok(())
            })?;
        }
        then(chain, rctx, |rc, _| {
            let results = rc.get(c"results")?;
            let mut total = 0.0;
            let mut passed = 0.0;
            results.for_each(|r| {
                total += 1.0;
                if r.get(c"ok")?.truthy()? {
                    passed += 1.0;
                }
                Ok(())
            })?;
            js_freeze(fields(
                rc,
                &[
                    ("total", num(rc, total)?),
                    ("passed", num(rc, passed)?),
                    ("failed", num(rc, total - passed)?),
                    ("results", results),
                ],
            )?)
        })
    })
}

fn expected_from_run_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let run = default_object(a[0])?;
    let parsed_val = run.get(c"parsed")?;
    let parsed = if parsed_val.truthy()? && parsed_val.kind()? == sys::ValueType::napi_object {
        parsed_val
    } else {
        fields(p, &[])?
    };
    let is_new = parsed.get(c"relation")?.is_string("new")?;
    let relation = if is_new { "new" } else { "same" };
    let tn = parsed.get(c"taskName")?;
    let goal = parsed.get(c"goal")?;
    let raw_name = if tn.truthy()? {
        fold_string(js_string(p, tn)?)?
    } else if goal.truthy()? {
        fold_string(js_string(p, goal)?)?
    } else {
        String::new()
    };
    let phase_val = parsed.get(c"phase")?;
    let phase = if phase_val.truthy()? {
        phase_val
    } else {
        null(p)?
    };
    let task_id = if is_new {
        null(p)?
    } else {
        let pid = parsed.get(c"taskId")?;
        if pid.truthy()? {
            pid
        } else {
            let rid = run.get(c"taskId")?;
            if rid.truthy()? {
                rid
            } else {
                null(p)?
            }
        }
    };
    let related = if is_new {
        let rel = parsed.get(c"relatedTaskId")?;
        if rel.truthy()? {
            rel
        } else {
            null(p)?
        }
    } else {
        null(p)?
    };
    fields(
        p,
        &[
            ("taskName", text(p, raw_name.trim())?),
            ("phase", phase),
            ("relation", text(p, relation)?),
            ("taskId", task_id),
            ("relatedTaskId", related),
        ],
    )
}

fn corpus_from_aux_runs_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let runs = a[0];
    let cases = array(p)?;
    let responses = fields(p, &[])?;
    if runs.is_array()? {
        let mut idx = 0usize;
        runs.for_each(|run| {
            let i = idx;
            idx += 1;
            if run.nullish()? {
                return Ok(());
            }
            let raw_text = run.get(c"rawText")?;
            if raw_text.kind()? != sys::ValueType::napi_string
                || fold_string(raw_text)?.trim().is_empty()
            {
                return Ok(());
            }
            let rid = run.get(c"runId")?;
            let id_str = if rid.truthy()? {
                fold_string(js_string(p, rid)?)?
            } else {
                format!("aux-run-{i}")
            };
            let id_js = text(p, &id_str)?;
            let mut ea = [run];
            let expected = expected_from_run_fn(p, &mut ea)?;
            let mut seen_ids: Vec<String> = Vec::new();
            let allowed = array(p)?;
            for cand in [
                run.get(c"priorTaskId")?,
                run.get(c"taskId")?,
                expected.get(c"taskId")?,
            ] {
                if cand.truthy()? {
                    let s = fold_string(js_string(p, cand)?)?;
                    if !seen_ids.contains(&s) {
                        seen_ids.push(s);
                        call(allowed, c"push", &[cand])?;
                    }
                }
            }
            let fb = {
                let p1 = run.get(c"priorTaskId")?;
                if p1.truthy()? {
                    p1
                } else {
                    let p2 = run.get(c"taskId")?;
                    if p2.truthy()? {
                        p2
                    } else {
                        null(p)?
                    }
                }
            };
            let sys_p = run.get(c"systemPrompt")?;
            let prm = run.get(c"prompt")?;
            call(
                cases,
                c"push",
                &[fields(
                    p,
                    &[
                        ("id", id_js),
                        (
                            "systemPrompt",
                            if sys_p.truthy()? { sys_p } else { text(p, "")? },
                        ),
                        ("prompt", if prm.truthy()? { prm } else { text(p, "")? }),
                        ("fallbackTaskId", fb),
                        ("allowedTaskIds", allowed),
                        ("expected", expected),
                    ],
                )?],
            )?;
            responses.set_key(id_js, raw_text)?;
            Ok(())
        })?;
    }
    fields(p, &[("cases", cases), ("responses", responses)])
}

pub(super) fn history_backtest<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "corpusFromAuxRuns",
                function(p, "corpusFromAuxRuns", 1, 1, corpus_from_aux_runs_fn)?,
            ),
            (
                "createFakeAuxModel",
                function(p, "createFakeAuxModel", 0, 1, create_fake_aux_model_fn)?,
            ),
            (
                "expectedFromRun",
                function(p, "expectedFromRun", 0, 1, expected_from_run_fn)?,
            ),
            (
                "runHistoryBacktest",
                function(p, "runHistoryBacktest", 2, 3, run_history_backtest_fn)?,
            ),
        ],
    )
}

// ── 3. macos-agent-build.js ─────────────────────────────────────────────────

const AGENT_SOURCE_FILES: [&str; 6] = [
    "MultiCCAgent.swift",
    "LidBrightnessBridge.h",
    "LidBrightnessBridge.m",
    "MultiCCAgentH264.swift",
    "AgentPermissions.swift",
    "MultiCCAgentRemoteInput.swift",
];
const BUILD_FILE: &str = "agent-build.json";

fn agent_dir<'a>(p: L<'a>, root: L<'a>) -> Result<L<'a>> {
    join_path(p, &[root, text(p, "scripts")?, text(p, "macos-agent")?])
}

fn source_hash_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let root = a[0];
    let fs_mod = if a[1].undefined()? {
        require(p, "node:fs")?
    } else {
        a[1]
    };
    let dir = agent_dir(p, root)?;
    let crypto = require(p, "node:crypto")?;
    let hash = call(crypto, c"createHash", &[text(p, "sha256")?])?;
    for file in AGENT_SOURCE_FILES {
        let full = join_path(p, &[dir, text(p, file)?])?;
        let data = call(fs_mod, c"readFileSync", &[full])?;
        call(hash, c"update", &[data])?;
    }
    call(hash, c"digest", &[text(p, "hex")?])
}

fn read_shipped_build_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let root = a[0];
    let fs_mod = if a[1].undefined()? {
        require(p, "node:fs")?
    } else {
        a[1]
    };
    let found = p.catch(|| {
        let dir = agent_dir(p, root)?;
        let full = join_path(p, &[dir, text(p, BUILD_FILE)?])?;
        let raw = call(fs_mod, c"readFileSync", &[full, text(p, "utf8")?])?;
        let data = json_call(p, c"parse", raw)?;
        let build_val = data.get(c"build")?;
        let is_safe =
            call(p.global()?.get(c"Number")?, c"isSafeInteger", &[build_val])?.truthy()?;
        let build_num = if is_safe && build_val.number()? > 0.0 {
            build_val.number()?
        } else {
            0.0
        };
        let sha_val = data.get(c"sourceSha256")?;
        let sha = if sha_val.kind()? == sys::ValueType::napi_string {
            sha_val
        } else {
            text(p, "")?
        };
        fields(p, &[("build", num(p, build_num)?), ("sourceSha256", sha)])
    })?;
    match found {
        Some(v) => Ok(v),
        None => fields(
            p,
            &[("build", num(p, 0.0)?), ("sourceSha256", text(p, "")?)],
        ),
    }
}

fn bump_build_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let root = a[0];
    let fs_mod = if a[1].undefined()? {
        require(p, "node:fs")?
    } else {
        a[1]
    };
    let mut args1 = [root, fs_mod];
    let current = read_shipped_build_fn(p, &mut args1)?;
    let mut args2 = [root, fs_mod];
    let sha = source_hash_fn(p, &mut args2)?;
    if current.get(c"sourceSha256")?.equals(sha)? {
        let out = fields(p, &[])?;
        out.spread_from(current)?;
        out.set(c"changed", flag(p, false)?)?;
        return Ok(out);
    }
    let next_build = current.get(c"build")?.number()? + 1.0;
    let next = fields(p, &[("build", num(p, next_build)?), ("sourceSha256", sha)])?;
    let json_text = call(
        p.global()?.get(c"JSON")?,
        c"stringify",
        &[next, null(p)?, num(p, 2.0)?],
    )?;
    let payload = cat(p, &[json_text, text(p, "\n")?])?;
    let full = join_path(p, &[agent_dir(p, root)?, text(p, BUILD_FILE)?])?;
    call(fs_mod, c"writeFileSync", &[full, payload])?;
    let out = fields(p, &[])?;
    out.spread_from(next)?;
    out.set(c"changed", flag(p, true)?)?;
    Ok(out)
}

pub(super) fn macos_agent_build<'a>(p: L<'a>) -> Result<L<'a>> {
    let files = js_freeze(strings(p, &AGENT_SOURCE_FILES)?)?;
    fields(
        p,
        &[
            ("AGENT_SOURCE_FILES", files),
            ("BUILD_FILE", text(p, BUILD_FILE)?),
            (
                "sourceHash",
                function(p, "sourceHash", 1, 2, source_hash_fn)?,
            ),
            (
                "readShippedBuild",
                function(p, "readShippedBuild", 1, 2, read_shipped_build_fn)?,
            ),
            ("bump", function(p, "bump", 1, 2, bump_build_fn)?),
        ],
    )
}

// ── 4. host-battery.js ──────────────────────────────────────────────────────

const BATTERY_CACHE_MS: f64 = 5000.0;
const BATTERY_PROBE_TIMEOUT_MS: f64 = 3000.0;

fn parse_pmset_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let raw = a[0];
    let str_val = if raw.truthy()? {
        js_string(p, raw)?
    } else {
        text(p, "")?
    };
    let unavail = binding(p)?.get(c"hostBatteryUnavailable")?;
    call(native(p)?, c"hostPmsetReading", &[str_val, unavail])
}

fn read_linux_battery<'a>(p: L<'a>, read_file: L<'a>, idx: usize) -> Result<L<'a>> {
    const NAMES: [&str; 2] = ["BAT0", "BAT1"];
    if idx >= NAMES.len() {
        return resolved(binding(p)?.get(c"hostBatteryUnavailable")?);
    }
    let name = NAMES[idx];
    let cap_path = text(p, &format!("/sys/class/power_supply/{name}/capacity"))?;
    let status_path = text(p, &format!("/sys/class/power_supply/{name}/status"))?;
    let lctx = state(
        p,
        &[
            ("readFile", read_file),
            ("statusPath", status_path),
            ("nextIdx", num(p, (idx + 1) as f64)?),
        ],
    )?;
    let read_cap = async_result(lctx, || {
        lctx.get(c"readFile")?
            .call_plain(&[cap_path, text(lctx, "utf8")?])
    })?;
    let step = then(read_cap, lctx, |lc, a| {
        let s = fold_string(js_string(lc, a[0])?)?;
        let trimmed = text(lc, s.trim())?;
        let percent = lc.global()?.get(c"Number")?.call_plain(&[trimmed])?;
        if !call(native(lc)?, c"hostBatteryCapacity", &[percent])?.truthy()? {
            let next = lc.get(c"nextIdx")?.number()? as usize;
            return read_linux_battery(lc, lc.get(c"readFile")?, next);
        }
        lc.set(c"percent", percent)?;
        let read_st = async_result(lc, || {
            lc.get(c"readFile")?
                .call_plain(&[lc.get(c"statusPath")?, text(lc, "utf8")?])
        })?;
        let safe_st = recover(read_st, lc, |lc, _| text(lc, ""))?;
        then(safe_st, lc, |lc, a| {
            let st_str = fold_string(js_string(lc, a[0])?)?;
            call(
                native(lc)?,
                c"hostLinuxReading",
                &[lc.get(c"percent")?, text(lc, st_str.trim())?],
            )
        })
    })?;
    recover(step, lctx, |lc, _| {
        let next = lc.get(c"nextIdx")?.number()? as usize;
        read_linux_battery(lc, lc.get(c"readFile")?, next)
    })
}

fn create_battery_reader_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let opts = default_object(a[0])?;
    let platform = {
        let v = opts.get(c"platform")?;
        if v.undefined()? {
            process(p)?.get(c"platform")?
        } else {
            v
        }
    };
    let run_fn = {
        let v = opts.get(c"run")?;
        if v.undefined()? {
            function(p, "run", 2, 2, |p, a| {
                let st = state(p, &[("cmd", a[0]), ("args", a[1])])?;
                promise(st, |st, cb| {
                    callbacks(st, cb)?;
                    let cp = require(st, "node:child_process")?;
                    let env_obj = fields(st, &[])?;
                    env_obj.spread_from(process(st)?.get(c"env")?)?;
                    env_obj.set(c"LC_ALL", text(st, "C")?)?;
                    let copts = fields(
                        st,
                        &[
                            ("windowsHide", flag(st, true)?),
                            ("timeout", num(st, BATTERY_PROBE_TIMEOUT_MS)?),
                            ("env", env_obj),
                        ],
                    )?;
                    let done = function(st, "", 2, 2, |st, a| {
                        if a[0].truthy()? {
                            st.get(c"reject")?.call_plain(&[a[0]])
                        } else {
                            st.get(c"resolve")?.call_plain(&[a[1]])
                        }
                    })?;
                    call(
                        cp,
                        c"execFile",
                        &[st.get(c"cmd")?, st.get(c"args")?, copts, done],
                    )?;
                    undef(st)
                })
            })?
        } else {
            v
        }
    };
    let read_file_fn = {
        let v = opts.get(c"readFile")?;
        if v.undefined()? {
            require(p, "node:fs/promises")?.get(c"readFile")?
        } else {
            v
        }
    };
    let now_fn = {
        let v = opts.get(c"now")?;
        if v.undefined()? {
            p.global()?.get(c"Date")?.get(c"now")?
        } else {
            v
        }
    };
    let rctx = state(
        p,
        &[
            ("platform", platform),
            ("run", run_fn),
            ("readFile", read_file_fn),
            ("now", now_fn),
            ("cached", null(p)?),
            ("cachedAt", num(p, 0.0)?),
            ("inflight", null(p)?),
        ],
    )?;
    function(rctx, "readBattery", 0, 0, |rc, _| {
        let cached = rc.get(c"cached")?;
        if cached.truthy()? {
            let now_val = rc.get(c"now")?.call_plain(&[])?.number()?;
            let cached_at = rc.get(c"cachedAt")?.number()?;
            if now_val - cached_at < BATTERY_CACHE_MS {
                return resolved(cached);
            }
        }
        let cur = rc.get(c"inflight")?;
        if cur.truthy()? {
            return Ok(cur);
        }
        let probe_job = async_result(rc, || {
            let plat = rc.get(c"platform")?;
            if plat.is_string("darwin")? {
                let job = rc
                    .get(c"run")?
                    .call_plain(&[text(rc, "/usr/bin/pmset")?, strings(rc, &["-g", "batt"])?])?;
                return then(job, rc, |rc, a| {
                    let mut args = [a[0]];
                    parse_pmset_fn(rc, &mut args)
                });
            }
            if plat.is_string("linux")? {
                return read_linux_battery(rc, rc.get(c"readFile")?, 0);
            }
            binding(rc)?.get(c"hostBatteryUnavailable")
        })?;
        let safe = recover(probe_job, rc, |rc, _| {
            binding(rc)?.get(c"hostBatteryUnavailable")
        })?;
        let recorded = then(safe, rc, |rc, a| {
            let val = a[0];
            rc.set(c"cached", val)?;
            rc.set(c"cachedAt", rc.get(c"now")?.call_plain(&[])?)?;
            Ok(val)
        })?;
        let settled = finally(recorded, rc, |rc, _| {
            rc.set(c"inflight", null(rc)?)?;
            undef(rc)
        })?;
        rc.set(c"inflight", settled)?;
        Ok(settled)
    })
}

pub(super) fn host_battery<'a>(p: L<'a>) -> Result<L<'a>> {
    let unavail = binding(p)?.get(c"hostBatteryUnavailable")?;
    fields(
        p,
        &[
            (
                "parsePmset",
                function(p, "parsePmset", 1, 1, parse_pmset_fn)?,
            ),
            (
                "createBatteryReader",
                function(p, "createBatteryReader", 0, 1, create_battery_reader_fn)?,
            ),
            ("UNAVAILABLE", unavail),
        ],
    )
}

// ── 5. ios-ota.js ───────────────────────────────────────────────────────────

pub(super) fn ios_ota<'a>(p: L<'a>) -> Result<L<'a>> {
    let re = p.global()?.get(c"RegExp")?;
    let ver_re = re.construct(&[text(p, "^[0-9A-Za-z][0-9A-Za-z._-]{0,79}$")?])?;
    let bundle_re = re.construct(&[text(p, "^[a-z0-9][a-z0-9.-]{1,127}$")?, text(p, "i")?])?;
    fields(
        p,
        &[
            ("IPA_NAME", text(p, "multicc-ios.ipa")?),
            ("MAX_SIDECAR_BYTES", num(p, (16 * 1024) as f64)?),
            ("VERSION_PATTERN", ver_re),
            ("BUNDLE_ID_PATTERN", bundle_re),
            (
                "xmlEscape",
                function(p, "xmlEscape", 1, 1, |p, a| {
                    call(native(p)?, c"iosEscape", &[js_string(p, a[0])?])
                })?,
            ),
            (
                "readLocalIpa",
                function(p, "readLocalIpa", 1, 1, |p, a| {
                    call(native(p)?, c"iosReadLocal", &[a[0]])
                })?,
            ),
            (
                "absoluteBaseUrl",
                function(p, "absoluteBaseUrl", 1, 1, |p, a| {
                    call(native(p)?, c"iosAbsoluteUrl", &[a[0]])
                })?,
            ),
            (
                "buildManifestXml",
                function(p, "buildManifestXml", 2, 2, |p, a| {
                    call(native(p)?, c"iosBuildManifest", &[a[0], a[1]])
                })?,
            ),
            (
                "createIosOta",
                function(p, "createIosOta", 1, 1, |p, a| {
                    call(native(p)?, c"iosOtaApi", &[a[0]])
                })?,
            ),
        ],
    )
}

// ── 6. git/queue.js ─────────────────────────────────────────────────────────

fn make_ttl_cache_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let base_ttl = a[0];
    let jitter = if a[1].undefined()? {
        num(p, 0.0)?
    } else {
        a[1]
    };
    let store = p.global()?.get(c"Map")?.construct(&[])?;
    let ctx = state(
        p,
        &[("store", store), ("baseTtl", base_ttl), ("jitter", jitter)],
    )?;
    fn calc_ttl(ctx: L<'_>) -> Result<f64> {
        let base = ctx.get(c"baseTtl")?.number()?;
        let jit = ctx.get(c"jitter")?.number()?;
        if jit != 0.0 {
            let r = call(ctx.global()?.get(c"Math")?, c"random", &[])?.number()?;
            Ok(base + (r * jit).floor())
        } else {
            Ok(base)
        }
    }
    fields(
        p,
        &[
            (
                "get",
                function(ctx, "get", 2, 2, |ctx, a| {
                    let now = call(ctx.global()?.get(c"Date")?, c"now", &[])?.number()?;
                    let st = ctx.get(c"store")?;
                    let hit = call(st, c"get", &[a[0]])?;
                    if hit.truthy()? && hit.get(c"expiry")?.number()? > now {
                        return hit.get(c"value");
                    }
                    let val = a[1].call_plain(&[])?;
                    let ttl = calc_ttl(ctx)?;
                    call(
                        st,
                        c"set",
                        &[
                            a[0],
                            fields(ctx, &[("value", val), ("expiry", num(ctx, now + ttl)?)])?,
                        ],
                    )?;
                    Ok(val)
                })?,
            ),
            (
                "set",
                function(ctx, "set", 2, 2, |ctx, a| {
                    let now = call(ctx.global()?.get(c"Date")?, c"now", &[])?.number()?;
                    let ttl = calc_ttl(ctx)?;
                    call(
                        ctx.get(c"store")?,
                        c"set",
                        &[
                            a[0],
                            fields(ctx, &[("value", a[1]), ("expiry", num(ctx, now + ttl)?)])?,
                        ],
                    )?;
                    undef(ctx)
                })?,
            ),
            (
                "delete",
                function(ctx, "delete", 1, 1, |ctx, a| {
                    call(ctx.get(c"store")?, c"delete", &[a[0]])?;
                    undef(ctx)
                })?,
            ),
            (
                "clear",
                function(ctx, "clear", 0, 0, |ctx, _| {
                    call(ctx.get(c"store")?, c"clear", &[])?;
                    undef(ctx)
                })?,
            ),
        ],
    )
}

pub(super) fn git_queue<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "runGit",
                function(p, "runGit", 2, 3, |p, a| {
                    let opts = if a[2].undefined()? {
                        fields(p, &[])?
                    } else {
                        a[2]
                    };
                    call(
                        binding(p)?.get(c"repoActor")?.get(c"defaultRepoActor")?,
                        c"runGit",
                        &[a[0], a[1], opts],
                    )
                })?,
            ),
            (
                "queueDepth",
                function(p, "queueDepth", 1, 1, |p, a| {
                    call(
                        binding(p)?.get(c"repoActor")?.get(c"defaultRepoActor")?,
                        c"queueDepth",
                        &[a[0]],
                    )
                })?,
            ),
            (
                "operationStatus",
                function(p, "operationStatus", 1, 1, |p, a| {
                    call(
                        binding(p)?.get(c"repoActor")?.get(c"defaultRepoActor")?,
                        c"status",
                        &[a[0]],
                    )
                })?,
            ),
            (
                "makeTtlCache",
                function(p, "makeTtlCache", 1, 2, make_ttl_cache_fn)?,
            ),
        ],
    )
}

// ── 7. http/error-presenter.js ──────────────────────────────────────────────

fn presentation_context_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let ctx = default_object(a[0])?;
    let contract = call(binding(p)?, c"getApiContract", &[])?;
    let safe_id = contract.get(c"safeId")?;
    let req_id = safe_id.call_plain(&[ctx.get(c"requestId")?])?;
    let corr_id = safe_id.call_plain(&[ctx.get(c"correlationId")?, req_id])?;
    fields(p, &[("requestId", req_id), ("correlationId", corr_id)])
}

fn present_error_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let err = a[0];
    let ctx_arg = a[1];
    let opts = default_object(a[2])?;
    let compat = opts.get(c"compatibility")?.truthy()?;
    let mapped = call(binding(p)?.get(c"httpErrors")?, c"mapError", &[err])?;
    let mut pa = [ctx_arg];
    let ids = presentation_context_fn(p, &mut pa)?;
    let contract = call(binding(p)?, c"getApiContract", &[])?;
    let body = call(
        contract,
        c"createErrorDto",
        &[fields(
            p,
            &[
                ("message", mapped.get(c"message")?),
                ("code", mapped.get(c"code")?),
                ("requestId", ids.get(c"requestId")?),
                ("correlationId", ids.get(c"correlationId")?),
            ],
        )?],
    )?;
    if compat {
        call(
            p.global()?.get(c"Object")?,
            c"assign",
            &[body, mapped.get(c"compatibility")?],
        )?;
    }
    js_freeze(fields(
        p,
        &[
            ("status", mapped.get(c"status")?),
            ("body", js_freeze(body)?),
        ],
    )?)
}

pub(super) fn error_presenter<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "presentError",
                function(p, "presentError", 1, 3, present_error_fn)?,
            ),
            (
                "presentationContext",
                function(p, "presentationContext", 0, 1, presentation_context_fn)?,
            ),
        ],
    )
}

// ── 8. upload-middleware.js ─────────────────────────────────────────────────

fn map_upload_error_fn<'a>(p: L<'a>, a: &mut [L<'a>]) -> Result<L<'a>> {
    let err = a[0];
    let err_cls = p.get(c"UploadPolicyError")?;
    if !err.nullish()? && err.instance_of(err_cls)? {
        return fields(
            p,
            &[
                ("status", err.get(c"status")?),
                ("code", err.get(c"code")?),
                ("error", err.get(c"message")?),
            ],
        );
    }
    let code = if err.truthy()? {
        err.get(c"code")?
    } else {
        undef(p)?
    };
    call(native(p)?, c"voiceUploadError", &[code])
}

pub(super) fn upload_middleware<'a>(p: L<'a>) -> Result<L<'a>> {
    let api = leaf_hosts::upload_policy(p)?;
    api.set(c"ports", ports(p)?)?;
    let map_fn = function(api, "mapUploadError", 1, 1, map_upload_error_fn)?;
    let send_fn = function(api, "sendUploadError", 2, 2, |p, a| {
        let mut ma = [a[1]];
        let mapped = map_upload_error_fn(p, &mut ma)?;
        let s = call(a[0], c"status", &[mapped.get(c"status")?])?;
        call(
            s,
            c"json",
            &[fields(
                p,
                &[
                    ("error", mapped.get(c"error")?),
                    ("code", mapped.get(c"code")?),
                ],
            )?],
        )?;
        undef(p)
    })?;
    let mime_fn = function(p, "voiceMimeAllowed", 1, 1, |p, a| {
        let v = if a[0].truthy()? {
            js_string(p, a[0])?
        } else {
            text(p, "application/octet-stream")?
        };
        call(native(p)?, c"voiceUploadMime", &[v])
    })?;
    fields(
        p,
        &[
            ("UPLOAD_LIMITS", api.get(c"UPLOAD_LIMITS")?),
            ("UploadPolicyError", api.get(c"UploadPolicyError")?),
            ("createAdmissionGate", api.get(c"createAdmissionGate")?),
            ("createUploadSuite", api.get(c"createUploadSuite")?),
            ("mapUploadError", map_fn),
            ("sendUploadError", send_fn),
            ("voiceMimeAllowed", mime_fn),
        ],
    )
}

// ── Batch 39 retired JS leaf facades ────────────────────────────────────────

pub(super) fn chat_error_persistence<'a>(p: L<'a>) -> Result<L<'a>> {
    let is_rec = function(p, "isRecoverableReconnect", 1, 1, |p, a| {
        let s = if a[0].truthy()? {
            js_string(p, a[0])?
        } else {
            text(p, "")?
        };
        let trimmed = call(s, c"trim", &[])?;
        call(native(p)?, c"chatRecoverableReconnect", &[trimmed])
    })?;
    fields(
        p,
        &[
            (
                "createErrorPersister",
                function(p, "createErrorPersister", 1, 1, leaf_hosts::error_persister)?,
            ),
            ("isRecoverableReconnect", is_rec),
        ],
    )
}

pub(super) fn macos_unlock_password<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "createUnlockPassword",
                function(
                    p,
                    "createUnlockPassword",
                    0,
                    1,
                    leaf_hosts::devices::unlock_password,
                )?,
            ),
            ("SERVICE", text(p, crate::unlock_keychain::SERVICE)?),
            (
                "MAX_PASSWORD_LENGTH",
                num(p, crate::unlock_keychain::MAX_PASSWORD_LENGTH)?,
            ),
        ],
    )
}

pub(super) fn macos_unlock_probe<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[
            (
                "createUnlockProbe",
                function(
                    p,
                    "createUnlockProbe",
                    0,
                    1,
                    leaf_hosts::devices::unlock_probe,
                )?,
            ),
            ("PROBE_SECONDS", num(p, 8.0)?),
            ("PROBE_TIMEOUT_MS", num(p, 10000.0)?),
        ],
    )
}

pub(super) fn fcm_transport<'a>(p: L<'a>) -> Result<L<'a>> {
    fields(
        p,
        &[(
            "createFcmTransport",
            function(
                p,
                "createFcmTransport",
                0,
                1,
                leaf_hosts::fcm::create_transport,
            )?,
        )],
    )
}

pub(super) fn ark_quota_host<'a>(p: L<'a>) -> Result<L<'a>> {
    leaf_hosts::devices::ark_quota(p)
}

pub(super) fn runtime_homes_janitor<'a>(p: L<'a>) -> Result<L<'a>> {
    let names = js_freeze(strings(
        p,
        &multicc_core::runtime_home_retention::COLLECTIONS,
    )?)?;
    fields(
        p,
        &[
            (
                "createRuntimeHomesJanitor",
                function(
                    p,
                    "createRuntimeHomesJanitor",
                    0,
                    1,
                    leaf_hosts::runtime_sweeper,
                )?,
            ),
            (
                "startRuntimeHomesJanitor",
                function(
                    p,
                    "startRuntimeHomesJanitor",
                    1,
                    1,
                    leaf_hosts::start_runtime_sweep,
                )?,
            ),
            ("DEFAULT_TTL_DAYS", num(p, leaf_hosts::RUNTIME_TTL_DAYS)?),
            ("HOME_DIR_NAMES", names),
        ],
    )
}

pub(super) fn task_facts<'a>(p: L<'a>) -> Result<L<'a>> {
    let create = function(p, "createTaskFactsRepository", 1, 1, |p, a| {
        let increment = function(p, "increment", 1, 1, |_, a| add_number(a[0], 1.))?;
        let api = call(
            native(p)?,
            c"taskFactRepository",
            &[fields(
                p,
                &[
                    ("store", a[0]),
                    ("equal", require(p, "node:util")?.get(c"isDeepStrictEqual")?),
                    ("increment", increment),
                ],
            )?],
        )?;
        let record = function(api, "recordEvaluation", 2, 2, |api, a| {
            let evaluation = a[1];
            call(
                api,
                c"evaluate",
                &[
                    a[0],
                    evaluation.get(c"expectedVersion")?,
                    evaluation.get(c"evaluation")?,
                    evaluation.get(c"eventId")?,
                ],
            )
        })?;
        js_freeze(fields(
            p,
            &[
                ("appendFact", api.get(c"appendFact")?),
                ("createProposal", api.get(c"createProposal")?),
                ("recordEvaluation", record),
                ("pendingEvents", api.get(c"pendingEvents")?),
                ("acknowledge", api.get(c"acknowledge")?),
                ("getProposal", api.get(c"getProposal")?),
                ("getFact", api.get(c"getFact")?),
            ],
        )?)
    })?;
    fields(p, &[("createTaskFactsRepository", create)])
}

pub(super) fn worktree_orphan_scan<'a>(p: L<'a>) -> Result<L<'a>> {
    let parse_list = function(p, "parseWorktreeList", 1, 1, |p, a| {
        let s = if a[0].truthy()? {
            js_string(p, a[0])?
        } else {
            text(p, "")?
        };
        call(native(p)?, c"parseOrphanWorktrees", &[s])
    })?;
    fields(
        p,
        &[
            (
                "createWorktreeOrphanScanner",
                function(
                    p,
                    "createWorktreeOrphanScanner",
                    0,
                    1,
                    leaf_hosts::orphans::create_scanner,
                )?,
            ),
            ("parseWorktreeList", parse_list),
        ],
    )
}

pub(super) fn tunnel_sakurafrp<'a>(p: L<'a>) -> Result<L<'a>> {
    let process_pattern = function(p, "processPattern", 1, 1, |p, a| {
        if a[0].kind()? == sys::ValueType::napi_string {
            return call(native(p)?, c"sakuraProcessPattern", &[a[0]]);
        }
        let re = p
            .global()?
            .get(c"RegExp")?
            .construct(&[text(p, r"[.*+?^${}()|[\]\\]")?, text(p, "g")?])?;
        let replaced = call(a[0], c"replace", &[re, text(p, r"\$&")?])?;
        cat(p, &[text(p, "^")?, replaced, text(p, "([[:space:]]|$)")?])
    })?;
    fields(
        p,
        &[
            (
                "findSakuraLauncher",
                function(
                    p,
                    "findSakuraLauncher",
                    0,
                    1,
                    leaf_hosts::devices::find_sakura,
                )?,
            ),
            (
                "restartSakuraLauncher",
                function(
                    p,
                    "restartSakuraLauncher",
                    1,
                    2,
                    leaf_hosts::devices::restart_sakura,
                )?,
            ),
            ("processPattern", process_pattern),
            (
                "diagnoseSakurafrp",
                function(
                    p,
                    "diagnoseSakurafrp",
                    0,
                    1,
                    leaf_hosts::devices::diagnose_sakura,
                )?,
            ),
        ],
    )
}

pub(super) fn ws_native_queue<'a>(p: L<'a>) -> Result<L<'a>> {
    let install = function(p, "installNativeQueue", 5, 5, |p, a| {
        let assign = binding(p)?.get(c"assignHostProperty")?;
        call(
            native(p)?,
            c"installWsQueue",
            &[a[0], a[1], a[2], a[3], a[4], assign],
        )
    })?;
    fields(p, &[("installNativeQueue", install)])
}
