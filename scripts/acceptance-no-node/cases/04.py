"""独立 Rust 网关的任务板、搜索和 Air 验收。"""

import os
from urllib.parse import quote, urlencode


def _json(ctx, method, path, *, status=200, body=None):
    response = ctx.http(method, path, body=body)
    ctx.require(response.status == status, f"{method} {path} 应返回 HTTP {status}，实际为 {response.status}")
    value = response.json()
    ctx.require(isinstance(value, dict), f"{method} {path} 应返回 JSON 对象")
    return value


def _path(segment):
    return quote(segment, safe="")


def _query(path, **params):
    return path + "?" + urlencode(params)


def _id(ctx, row, key, detail):
    value = row.get(key) if isinstance(row, dict) else None
    ctx.require(isinstance(value, str) and bool(value), detail)
    return value


def _find(ctx, rows, key, value, detail):
    ctx.require(isinstance(rows, list), f"{detail}缺少列表")
    matches = [row for row in rows if isinstance(row, dict) and row.get(key) == value]
    ctx.require(len(matches) == 1, f"{detail}应唯一命中 {value!r}（实际 {len(matches)} 条）")
    return matches[0]


def _project(ctx, name):
    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("04 验收需要 Git 初始化隔离项目")
    repo = ctx.work / name
    repo.mkdir()
    ctx.command(f"{name}-git-init", [git, "init", "--quiet", "-b", "main", "--template="],
                cwd=repo, timeout=15)
    ctx.command(f"{name}-git-commit",
                [git, "-c", "commit.gpgSign=false", "-c", f"core.hooksPath={os.devnull}",
                 "commit", "--quiet", "--allow-empty", "-m", "Isolated project"],
                cwd=repo, timeout=15)
    directory = _json(ctx, "POST", "/api/directories", body={"name": name, "path": str(repo)})
    ctx.require(directory.get("name") == name, "注册目录后应返回实际项目名称")
    return _id(ctx, directory, "id", "注册目录后应返回项目 ID")


def _search(ctx, directory, query):
    response = _json(ctx, "GET", _query("/api/task-board/search", dirId=directory, q=query))
    ctx.require(response.get("ok") is True, "任务板检索应返回业务成功")
    ctx.require(response.get("query") == query, "检索响应应对应本次查询")
    rows = response.get("results")
    ctx.require(isinstance(rows, list) and response.get("count") == len(rows), "检索数量与结果不符")
    return rows


def _plan_views(ctx, directory, task, session, token, title):
    hit = _find(ctx, _search(ctx, directory, token), "taskId", task, "任务板搜索")
    ctx.require(hit.get("title") == title and hit.get("dirId") == directory, "检索应显示更新后的标题和项目")

    graph = _json(ctx, "GET", _query("/api/task-graph", dirId=directory))
    node = _find(ctx, graph.get("nodes"), "id", task, "任务板任务图")
    ctx.require(
        node.get("kind") == "task" and node.get("title") == title and node.get("workflowStage") == "doing",
        "任务图应显示同一任务及移动后的计划阶段",
    )
    page = _json(ctx, "GET", _query("/api/air/page", dirId=directory, query=token, status="all"))
    card = _find(ctx, page.get("tasks"), "id", task, "Air 分页")
    ctx.require(
        page.get("ok") is True and card.get("title") == title
        and card.get("dirId") == directory and card.get("workflowStage") == "doing"
        and card.get("sessionId") == session,
        "Air 应显示同一个项目中的计划任务、最新阶段和绑定会话",
    )
    return tuple((row.get("title"), row.get("dirId"), row.get("status")) for row in (hit, node, card))


def _plan_case(ctx):
    directory = _project(ctx, "04-planning")
    old_token = "marigoldatlas"
    token = "winterbeacon"
    title = f"{token} release plan"
    created = _json(ctx, "POST", "/api/task-board/tasks", body={
        "dirId": directory, "title": f"{old_token} draft", "workflowStage": "inbox",
    })
    task = _id(ctx, created.get("task"), "id", "创建计划后应返回任务 ID")
    before = created["task"].get("planningRevision")
    ctx.require(
        created.get("ok") is True and created["task"].get("workflowStage") == "inbox"
        and type(before) in (int, float) and before >= 1,
        "创建计划后应返回初始阶段和计划版本",
    )
    _find(ctx, _search(ctx, directory, old_token), "taskId", task, "创建后的任务板搜索")

    task_path = f"/api/task-board/tasks/{_path(task)}"
    updated = _json(ctx, "POST", task_path + "/update", body={
        "title": title, "description": "Validate the Rust task board after a gateway restart.",
        "priority": "high", "expectedRevision": before,
    })
    changed = updated.get("task") or {}
    ctx.require(
        updated.get("ok") is True and changed.get("id") == task and changed.get("title") == title
        and changed.get("priority") == "high" and changed.get("planningRevision") == before + 1,
        "编辑应实际更新同一任务的标题、优先级和计划版本",
    )
    moved = _json(ctx, "POST", task_path + "/move", body={
        "workflowStage": "doing", "expectedRevision": before + 1,
    })
    moved_task = moved.get("task") or {}
    ctx.require(
        moved.get("ok") is True and moved_task.get("id") == task
        and moved_task.get("workflowStage") == "doing" and moved_task.get("planningRevision") == before + 2,
        "移动计划应保存新阶段并再次递增计划版本",
    )
    binding = _json(ctx, "POST", task_path + "/chat-session", body={})
    ctx.require(binding.get("ok") is True, "计划任务应通过任务板绑定会话")
    session = _id(ctx, binding, "sessionId", "绑定计划任务后应返回会话 ID")
    views_before = _plan_views(ctx, directory, task, session, token, title)
    ctx.require(
        all(row.get("taskId") != task for row in _search(ctx, directory, old_token)),
        "改名后旧标题查询不应命中该任务",
    )

    ctx.restart()
    refused = _json(ctx, "POST", task_path + "/update", status=409, body={
        "title": "stale write must not land", "expectedRevision": before + 1,
    })
    ctx.require(refused.get("error") == "revision_conflict", "重启后仍应拒绝过期的计划版本")
    ctx.require(
        _plan_views(ctx, directory, task, session, token, title) == views_before,
        "重启和拒绝过期写入后，任务板、搜索和 Air 应保留同一份计划",
    )
    return task, moved_task["planningRevision"], title


def _header(response, name):
    return next((value for key, value in response.headers.items() if key.lower() == name), None)


def _air_incremental_case(ctx, plan):
    task, revision, title = plan
    snapshot = ctx.http("GET", "/api/air")
    etag = _header(snapshot, "etag")
    ctx.require(snapshot.status == 200 and isinstance(etag, str) and bool(etag),
                "Air 快照返回可用于条件请求的 ETag")
    initial_card = _find(ctx, snapshot.json().get("tasks"), "id", task, "初始 Air 快照")
    ctx.require(initial_card.get("title") == title, "初始快照包含待更新的真实计划")

    conditional = {"If-None-Match": etag}
    unchanged = ctx.http("GET", "/api/air", headers=conditional)
    ctx.require(unchanged.status == 304 and not unchanged.content
                and _header(unchanged, "etag") == etag,
                "原 ETag 在快照不变时返回带同一 ETag 的空 304")

    sync = "/api/air/sync"
    bootstrap_url = _query(sync, dayStart=0, include=task)
    bootstrap = _json(ctx, "GET", bootstrap_url)
    cursor = _id(ctx, bootstrap, "cursor", "更新前的 Air bootstrap")
    initial_card = _find(ctx, bootstrap.get("tasks"), "id", task, "更新前的 Air bootstrap")
    ctx.require(bootstrap.get("ok") is True and initial_card.get("title") == title,
                "起始游标对应包含旧标题的读模型")

    new_title = "acceptance-air-incremental after conditional snapshot"
    update = _json(ctx, "POST", f"/api/task-board/tasks/{_path(task)}/update",
                   body={"title": new_title, "expectedRevision": revision})
    updated = update.get("task") or {}
    ctx.require(update.get("ok") is True and updated.get("id") == task
                and updated.get("title") == new_title and updated.get("planningRevision") == revision + 1,
                "真实规划写入更新同一任务和修订号")

    delta = _json(ctx, "GET", _query(sync, dayStart=0, cursor=cursor))
    next_cursor = _id(ctx, delta, "cursor", "Air 增量")
    epoch, separator, position = cursor.rpartition(":")
    next_epoch, next_separator, next_position = next_cursor.rpartition(":")
    ctx.require(delta.get("ok") is True and delta.get("reset") is not True
                and separator and next_separator and epoch == next_epoch
                and position.isdecimal() and next_position.isdecimal() and int(next_position) > int(position),
                "同一服务进程在有效游标上推进增量")
    event = _find(ctx, delta.get("events"), "type", "air_delta", "Air 增量事件")
    card = _find(ctx, event.get("tasks"), "id", task, "增量中的计划任务")
    ctx.require(event.get("previous") == cursor and event.get("cursor") == next_cursor
                and card.get("title") == new_title,
                "增量明确链接原游标并包含同一任务的新标题")

    refreshed = ctx.http("GET", "/api/air", headers=conditional)
    new_etag = _header(refreshed, "etag")
    ctx.require(refreshed.status == 200 and isinstance(new_etag, str) and bool(new_etag) and new_etag != etag,
                "更新后旧 ETag 失效并返回新的快照")
    card = _find(ctx, refreshed.json().get("tasks"), "id", task, "更新后的 Air 快照")
    ctx.require(card.get("title") == new_title, "更新后的条件请求读到同一任务的新标题")

    ctx.restart()
    reset = _json(ctx, "GET", _query(sync, dayStart=0, cursor=next_cursor))
    reset_cursor = _id(ctx, reset, "cursor", "重启后的 Air reset")
    ctx.require(reset.get("ok") is True and reset.get("reset") is True
                and reset_cursor.rpartition(":")[0] != epoch,
                "重启后旧进程游标被拒绝并返回新游标序列")
    restarted = _json(ctx, "GET", bootstrap_url)
    restarted_cursor = _id(ctx, restarted, "cursor", "重启后的 Air bootstrap")
    card = _find(ctx, restarted.get("tasks"), "id", task, "重启后的 Air bootstrap")
    ctx.require(restarted.get("ok") is True
                and restarted_cursor.rpartition(":")[0] == reset_cursor.rpartition(":")[0]
                and card.get("title") == new_title,
                "重启后的完整视图仍包含原任务和持久化的新标题")


def _employee(ctx, name):
    created = _json(ctx, "POST", "/api/employees", status=201, body={
        "name": name, "rolePrompt": f"Review the isolated acceptance scenario for {name}.",
        "runtime": {"cli": "claude"},
    })
    return _id(ctx, created.get("employee"), "id", f"创建员工 {name} 后应返回员工 ID")


def _assigned_view(ctx, directory, task, session, employee, title):
    snapshot = _json(ctx, "GET", "/api/air")
    card = _find(ctx, snapshot.get("tasks"), "id", task, "Air 快照")
    ctx.require(
        snapshot.get("ok") is True and card.get("dirId") == directory and card.get("title") == title
        and card.get("sessionId") == session and card.get("assigneeEmployeeId") == employee,
        "Air 快照应显示同一个任务、会话和当前员工",
    )
    page = _json(ctx, "GET", _query("/api/air/page", dirId=directory, assignee=employee, ids=task))
    filtered = _find(ctx, page.get("tasks"), "id", task, "Air 员工筛选")
    ctx.require(filtered.get("assigneeEmployeeId") == employee, "员工筛选应基于已保存的任务归属")
    side = _json(ctx, "GET", f"/api/air/tasks/{_path(task)}/open?visit=0")
    ctx.require(
        side.get("taskId") == task and side.get("sessionId") == session and side.get("readOnly") is False,
        "打开任务应返回同一可写会话",
    )
    roles = side.get("roleBindings")
    bindings = roles.get("bindings") if isinstance(roles, dict) else None
    ctx.require(isinstance(bindings, list), "任务应返回可核对的角色绑定")
    employee_roles = [row for row in bindings if row.get("employeeId") == employee]
    ctx.require(
        len(employee_roles) == 1 and employee_roles[0].get("locked") is True,
        "任务角色快照应保留当前员工的锁定绑定",
    )
    return roles


def _assignee_case(ctx):
    directory = _project(ctx, "04-assignee")
    original = _employee(ctx, "Acceptance initial reviewer")
    replacement = _employee(ctx, "Acceptance replacement reviewer")
    ctx.require(original != replacement, "改派需要两个不同的真实员工记录")
    title = "Copperharbour ownership"
    created = _json(ctx, "POST", "/api/air/tasks", body={
        "dirId": directory, "title": title, "clientMsgId": "no-node-04-assignee",
        "assigneeEmployeeId": original, "cli": "claude",
    })
    task = _id(ctx, created, "taskId", "Air 创建任务应返回任务 ID")
    session = _id(ctx, created, "sessionId", "Air 创建任务应返回会话 ID")
    _assigned_view(ctx, directory, task, session, original, title)

    path = f"/api/air/tasks/{_path(task)}/employee"
    assigned = _json(ctx, "POST", path, body={"assigneeEmployeeId": replacement})
    version = assigned.get("employeeAssignmentVersion")
    ctx.require(
        assigned.get("ok") is True and assigned.get("taskId") == task
        and assigned.get("sessionId") == session and assigned.get("assigneeEmployeeId") == replacement
        and type(version) in (int, float) and version >= 1,
        "改派应更新同一任务并返回员工归属版本",
    )
    roles = _assigned_view(ctx, directory, task, session, replacement, title)
    ctx.require(
        all(row.get("employeeId") != original for row in roles["bindings"]),
        "新角色快照不应保留前一名员工的锁定绑定",
    )
    stale = _json(ctx, "POST", path, status=409, body={
        "assigneeEmployeeId": original, "expectedVersion": version - 1,
    })
    ctx.require(stale.get("code") == "employee_assignment_version_conflict", "改派应拒绝过期的归属版本")
    invalid = _json(ctx, "POST", path, status=400, body={"assigneeEmployeeId": [original]})
    ctx.require(invalid.get("code") == "invalid_employee_input", "归属字段为数组时应拒绝写入")

    ctx.restart()
    ctx.require(
        _assigned_view(ctx, directory, task, session, replacement, title) == roles,
        "重启后应读到有效改派的会话、员工和角色版本，拒绝的请求不能参与持久化",
    )
    _find(ctx, _search(ctx, directory, "Copperharbour"), "taskId", task, "重启后的已改派任务搜索")


def _missing_case(ctx):
    task = "tsk_no_node_04_nonexistent"
    absent = _json(
        ctx, "POST", f"/api/task-board/tasks/{task}/update",
        status=404, body={"title": "This must never create a task"},
    )
    ctx.require(absent.get("error") == "task_not_found", "更新不存在的任务应明确返回 task_not_found")
    open_task = _json(ctx, "GET", f"/api/air/tasks/{task}/open?visit=0", status=404)
    ctx.require(open_task.get("code") == "task_not_found", "Air 打开不存在的任务应明确拒绝")


def run(ctx):
    plan = None
    with ctx.case("task-plan-owner-search"):
        ctx.gateway()
        _missing_case(ctx)
        plan = _plan_case(ctx)
    with ctx.case("air-snapshot"):
        ctx.gateway()
        _assignee_case(ctx)
    with ctx.case("air-http-incremental", covers=("air-snapshot",)):
        if plan is None:
            ctx.block("Air 增量验收需要前置用例已创建的真实计划任务")
        _air_incremental_case(ctx, plan)
