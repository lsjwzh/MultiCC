"""Exercise the public session lifecycle on the standalone Rust gateway."""

from pathlib import Path
import runpy
from urllib.parse import quote

from wire import chat as connect_chat, json_response


def _nonempty_string(ctx, record, field, source):
    value = record.get(field) if isinstance(record, dict) else None
    ctx.require(isinstance(value, str) and bool(value), f"{source} 应返回非空的 {field}")
    return value


def _fields(ctx, record, expected, source):
    ctx.require(isinstance(record, dict), f"{source} 应返回会话对象")
    for field, value in expected.items():
        actual = record.get(field)
        equal = actual is value if isinstance(value, bool) else actual == value
        ctx.require(equal, f"{source} 的 {field} 应为 {value!r}，实际为 {actual!r}")


def _session_path(session_id, *, v1=False):
    prefix = "/api/v1/sessions" if v1 else "/api/sessions"
    return f"{prefix}/{quote(session_id, safe='')}"


def _create_and_configure(ctx, directory_id, kind):
    create_path = f"/api/directories/{quote(directory_id, safe='')}/sessions"
    original = {
        "kind": kind,
        "cli": "codex",
        "label": f"03 {kind} 初始标签",
        "rolePrompt": f"03 {kind} 初始角色配置",
    }
    body = {**original, "clientMsgId": "acceptance-03-chat"} if kind == "chat" else original
    created = json_response(ctx, "POST", create_path, body=body)
    session_id = _nonempty_string(ctx, created, "id", f"创建 {kind} 会话")
    identity = {"id": session_id, "dirId": directory_id, "cli": original["cli"]}
    _fields(ctx, created, {**identity, **original, "autoCommit": True}, f"创建 {kind} 会话")

    changes = {
        "label": f"03 {kind} 已修改标签",
        "rolePrompt": f"03 {kind} 已保存的角色配置",
        "autoCommit": False,
    }
    updated = json_response(ctx, "PATCH", _session_path(session_id), body=changes)
    expected = {**identity, **changes}
    if kind == "chat":
        expected["taskBoundTaskId"] = _nonempty_string(
            ctx, created, "taskId", "创建任务绑定的聊天会话",
        )
    _fields(ctx, updated, {**expected, "kind": kind}, f"修改 {kind} 会话")
    return expected, created


def _session_views(ctx, chat, terminal):
    for kind, expected in (("chat", chat), ("terminal", terminal)):
        detail = json_response(ctx, "GET", _session_path(expected["id"]))
        _fields(ctx, detail, expected, f"{kind} 会话详情")
        versioned = json_response(ctx, "GET", _session_path(expected["id"], v1=True))
        ctx.require(isinstance(versioned, dict), "v1 会话详情应返回 JSON 对象")
        selected = {key: expected[key] for key in ("id", "dirId", "cli", "label", "autoCommit")}
        _fields(ctx, versioned.get("session"), {**selected, "kind": kind}, f"v1 {kind} 会话详情")

    rows = json_response(ctx, "GET", "/api/sessions")
    ctx.require(isinstance(rows, list), "共享会话列表应返回数组")
    ctx.require(
        all(isinstance(row, dict) for row in rows),
        "共享会话列表必须由会话对象组成",
    )
    matching = [row for row in rows if row.get("id") == terminal["id"]]
    ctx.require(len(matching) == 1, "共享列表应恰好包含一条普通终端会话")
    _fields(ctx, matching[0], {**terminal, "kind": "terminal"}, "共享会话列表")
    ctx.require(
        all(row.get("id") != chat["id"] for row in rows),
        "任务绑定的聊天会话应通过它的详情访问",
    )


def _verify_removed(ctx, *session_ids):
    for session_id in session_ids:
        legacy = json_response(ctx, "GET", _session_path(session_id), status=404)
        ctx.require(
            isinstance(legacy, dict) and legacy.get("error") == "Session not found",
            f"会话 {session_id} 删除后应返回旧版会话不存在错误",
        )
        versioned = json_response(ctx, "GET", _session_path(session_id, v1=True), status=404)
        ctx.require(
            isinstance(versioned, dict) and versioned.get("code") == "session_not_found",
            f"会话 {session_id} 删除后应返回 v1 session_not_found",
        )
    rows = json_response(ctx, "GET", "/api/sessions")
    ctx.require(isinstance(rows, list), "删除后的共享会话列表应返回数组")
    ctx.require(
        all(isinstance(row, dict) and row.get("id") not in session_ids for row in rows),
        "共享会话列表不得再含已删除的会话",
    )


def run(ctx) -> None:
    configured = None
    with ctx.case("session-create-configure"):
        git = ctx.bin / "git"
        if not git.is_file():
            ctx.block("03 需要隔离环境中的 Git 来创建会话工作树")
        workspace = (ctx.work / "session-lifecycle").resolve()
        ctx.gateway()
        directory = json_response(
            ctx, "POST", "/api/directories",
            body={"name": "03 Session Lifecycle", "path": str(workspace), "create": True},
        )
        directory_id = _nonempty_string(ctx, directory, "id", "登记会话验收目录")
        base_branch = _nonempty_string(ctx, directory, "baseBranch", "登记会话验收目录")
        ctx.require(
            directory.get("path") == str(workspace) and (workspace / ".git").exists(),
            "产品应在隔离路径中登记并初始化 Git 目录",
        )
        chat, _ = _create_and_configure(ctx, directory_id, "chat")
        terminal, created = _create_and_configure(ctx, directory_id, "terminal")
        ctx.require(chat["id"] != terminal["id"], "聊天与终端会话必须拥有不同 ID")
        checkout = Path(_nonempty_string(ctx, created, "worktreePath", "创建终端会话"))
        ctx.require(
            checkout.is_absolute() and checkout != workspace and checkout.is_relative_to(workspace)
            and checkout.resolve() == checkout and (checkout / ".git").is_file(),
            "终端会话应在隔离仓库内创建 Git 工作树",
        )
        branch = _nonempty_string(ctx, created, "branch", "创建终端会话")
        head = ctx.command(
            "03-terminal-branch", [git, "symbolic-ref", "HEAD"], cwd=checkout,
        )
        # The command log also contains Git launcher diagnostics from the sandbox.
        ctx.require(
            f"refs/heads/{branch}" in head.splitlines() and branch != base_branch,
            "终端工作树应检出会话自己的分支",
        )
        restart = json_response(ctx, "POST", f"{_session_path(chat['id'])}/restart", status=400)
        _fields(ctx, restart, {"error": "restart only applies to terminal sessions"}, "对聊天会话请求终端重启")
        _session_views(ctx, chat, terminal)
        configured = (chat, terminal, checkout, branch)

    with ctx.case("session-recover-delete"):
        if configured is None:
            ctx.block("前置用例未完成会话创建和配置")
        chat, terminal, checkout, branch = configured
        marker = checkout / "03-uncommitted.txt"
        contents = "03 terminal worktree changes\n"
        with marker.open("x", encoding="utf-8") as stream:
            stream.write(contents)
        ctx.restart()
        _session_views(ctx, chat, terminal)
        ctx.require(marker.read_text(encoding="utf-8") == contents, "网关重启后应保留终端工作树中的未提交内容")

        terminal_path = _session_path(terminal["id"])
        dirty = json_response(ctx, "DELETE", terminal_path, status=409)
        _fields(
            ctx, dirty, {"ok": False, "blocked": True, "reasons": ["dirty"]},
            "删除含未提交内容的终端会话",
        )
        _fields(ctx, json_response(ctx, "GET", terminal_path), terminal, "拒绝删除后的终端会话")
        ctx.require(marker.read_text(encoding="utf-8") == contents, "拒绝删除后应保留未提交文件")
        marker.unlink()

        deleted = json_response(ctx, "DELETE", terminal_path)
        ctx.require(isinstance(deleted, dict) and deleted.get("ok") is True, "终端会话删除应成功")
        _verify_removed(ctx, terminal["id"])
        ctx.require(not checkout.exists(), "成功删除终端会话后应移除 Git 工作树")
        ctx.command(
            "03-terminal-branch-removed", [git, "show-ref", "--verify", "--quiet", f"refs/heads/{branch}"],
            cwd=workspace, expected=1,
        )

        # The task owns the chat record. Ordinary session deletion preserves
        # this binding, and the task deletion route disposes of both objects.
        refused = json_response(ctx, "DELETE", _session_path(chat["id"]), status=400)
        ctx.require(
            isinstance(refused, dict) and refused.get("code") == "task_bound_session"
            and refused.get("taskId") == chat["taskBoundTaskId"],
            "直接删除任务绑定的聊天会话应返回所属任务",
        )
        task_id = quote(chat["taskBoundTaskId"], safe="")
        with connect_chat(ctx, chat["id"]) as connection:
            init = connection.until("system", predicate=lambda frame: frame.get("subtype") == "init")
            _fields(ctx, init, {"session": chat["id"]}, "删除前的聊天订阅")
            deleted = json_response(ctx, "DELETE", f"/api/task-board/tasks/{task_id}")
            _fields(ctx, deleted, {"ok": True, "deleted": True}, "删除所属任务并级联聊天会话")
            event = connection.until("session_deleted")
            _fields(ctx, event, {"sessionId": chat["id"]}, "已连接客户端的会话删除事件")
            closed = connection.until("__closed__")
            _fields(ctx, closed, {"code": 1000}, "旧聊天连接的关闭帧")

        _verify_removed(ctx, chat["id"])

        ctx.restart()
        _verify_removed(ctx, chat["id"], terminal["id"])

    _run_task_bound(ctx)


api = runpy.run_path(str(Path(__file__).with_name("chat_scenario_fixtures.py")))["api"]


def register(ctx, name):
    ctx.gateway()
    directory = api(ctx,"POST","/api/directories",{"name":name,"path":str(ctx.work / name),"create":True})
    return f"/api/directories/{directory['id']}/sessions"


def _run_task_bound(ctx):
    with ctx.case("task-bound-session-create-configure", covers=["session-create-configure"]):
        route = register(ctx,"configuration")
        request = {"cli":"claude","kind":"chat","label":"First","clientMsgId":"session-creation"}
        created = api(ctx,"POST",route,request)
        sid, task = created["id"], created["taskId"]
        ctx.require(sid and task and created["taskBoundTaskId"] == task,"chat creation assigned a task and session")
        replay = api(ctx,"POST",route,request)
        ctx.require((replay["id"],replay["taskId"]) == (sid,task),"creation retry reused both identities")
        conflict = api(ctx,"POST",route,dict(request,label="Other"),409)
        ctx.require(bool(conflict["error"]),"changed creation payload refused")
        session = f"/api/sessions/{sid}"
        updated = api(ctx,"PATCH",session,{"label":"Configured","autoCommit":False})
        ctx.require(updated["label"] == "Configured" and updated["autoCommit"] is False,
                    "renaming and auto-commit preference applied")
        api(ctx,"PATCH",session,{"cli":"codex"},400)
        current = api(ctx,"GET",session)
        ctx.require(current["cli"] == "claude" and current["label"] == "Configured",
                    "rejected CLI mutation preserved the configured session")

    with ctx.case("task-bound-session-recover-delete", covers=["session-recover-delete"]):
        route = register(ctx,"recovery")
        created = api(ctx,"POST",route,{"cli":"claude","kind":"chat","label":"Recover me"})
        sid, task = created["id"], created["taskId"]
        session = f"/api/sessions/{sid}"
        api(ctx,"PATCH",session,{"label":"Recovered","autoCommit":False})
        ctx.restart()
        recovered = api(ctx,"GET",session)
        ctx.require(recovered["label"] == "Recovered" and recovered["autoCommit"] is False
                    and recovered["taskBoundTaskId"] == task,"session binding and preferences survived restart")
        guard = api(ctx,"DELETE",session,status=400)
        ctx.require(guard["code"] == "task_bound_session" and guard["taskId"] == task,
                    "bound room identifies its owner on direct delete")
        retention = api(ctx,"DELETE",session+"?force=1",status=409)
        ctx.require(retention["code"] == "TASK_HISTORY_REFERENCED" and task in retention["taskIds"],
                    "task history remains protected even on force delete")
        ctx.require(api(ctx,"DELETE",f"/api/task-board/tasks/{task}")["deleted"],"owning task disposed room")
        api(ctx,"GET",session,status=404)
        ctx.restart()
        api(ctx,"GET",session,status=404)
