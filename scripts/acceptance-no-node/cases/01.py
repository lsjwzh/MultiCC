"""Exercise the public routes backed by the durable session and directory owner."""

import json
import sqlite3
from contextlib import closing
from urllib.parse import quote

from owner_protocol import exchange
from wire import write_json


DIRECTORY_FIELDS = ("id", "name", "path", "createdAt", "baseBranch", "gitInitialized")
SESSION_FIELDS = ("id", "dirId", "label", "cli", "rolePrompt", "autoCommit")


def _request(ctx, method, path, *, status=200, body=None):
    response = ctx.http(method, path, body=body)
    detail = f"{method} {path}: 预期 HTTP {status}，收到 {response.status}"
    if response.status != status:
        detail += f": {response.text[:500]}"
    ctx.require(
        response.status == status,
        detail,
    )
    return response.json()


def _git_workspace(ctx, slug):
    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("创建隔离的验收工作区需要 Git")
    path = ctx.work / f"owner-{slug}"
    path.mkdir()
    ctx.command(f"01-{slug}-git-init",
                [git, "init", "--initial-branch=main", "--template="], cwd=path, timeout=15)
    ctx.command(f"01-{slug}-git-commit",
                [git, "commit", "--allow-empty", "-m", "isolated acceptance fixture"],
                cwd=path, timeout=15)
    return path.resolve()


def _create_directory(ctx, slug):
    workspace = _git_workspace(ctx, slug)
    request = {"name": f"存储验收 {slug}", "path": str(workspace)}
    directory = _request(ctx, "POST", "/api/directories", body=request)
    ctx.require(isinstance(directory, dict), "目录登记应返回目录对象")
    ctx.require(
        isinstance(directory.get("id"), str) and bool(directory["id"]),
        "目录登记应返回非空 ID",
    )
    _require_fields(ctx, directory, {
        **request,
        "baseBranch": "main",
        "gitInitialized": True,
    }, "目录创建")
    ctx.require(isinstance(directory.get("createdAt"), str) and bool(directory["createdAt"]),
                "目录登记应返回创建时间")
    return directory


def _directory_sessions_path(directory):
    directory_id = quote(directory["id"], safe="")
    return f"/api/directories/{directory_id}/sessions"


def _create_session(ctx, directory, session_request):
    session = _request(
        ctx, "POST", _directory_sessions_path(directory), body=session_request,
    )
    ctx.require(isinstance(session, dict), "会话创建应返回会话对象")
    ctx.require(isinstance(session.get("id"), str) and bool(session["id"]),
                "会话创建应返回非空 ID")
    expected = {field: value for field, value in session_request.items() if field != "clientMsgId"}
    _require_fields(ctx, session, {**expected, "dirId": directory["id"]}, "会话创建")
    ctx.require(isinstance(session.get("createdAt"), str) and bool(session["createdAt"]),
                "会话创建应返回创建时间")
    return session


def _require_fields(ctx, actual, expected, source):
    for field, value in expected.items():
        ctx.require(
            field in actual and actual[field] == value,
            f"{source} 的 {field} 应为 {value!r}，实际为 {actual.get(field)!r}",
        )


def _only_row(ctx, rows, field, expected, source):
    ctx.require(isinstance(rows, list), f"{source} 应返回记录数组")
    matches = [row for row in rows if isinstance(row, dict) and row.get(field) == expected]
    ctx.require(len(matches) == 1, f"{source} 应恰有一条 {field}={expected!r} 的记录")
    return matches[0]


def _read_public(ctx, directory, session):
    dirs = _request(ctx, "GET", "/api/directories")
    row = _only_row(ctx, dirs, "path", directory["path"], "目录列表")
    _require_fields(ctx, row, {field: directory[field] for field in DIRECTORY_FIELDS}, "目录列表")

    path = f"/api/sessions/{quote(session['id'], safe='')}"
    row = _request(ctx, "GET", path)
    ctx.require(isinstance(row, dict), "会话详情应返回记录对象")
    _require_fields(ctx, row, {field: session[field] for field in _session_fields(session)},
                    "会话详情")


def _session_fields(session):
    if isinstance(session.get("taskBoundTaskId"), str):
        return (*SESSION_FIELDS, "taskBoundTaskId")
    return SESSION_FIELDS


def _state_document(ctx, raw, kind):
    document = json.loads(raw)
    ctx.require(isinstance(document, dict), f"{kind}.json 应使用状态封装")
    schema = document.get("__multiccSchema")
    ctx.require(isinstance(schema, dict), f"{kind}.json 缺少状态 schema")
    _require_fields(ctx, schema, {"kind": kind, "version": 1}, f"{kind}.json schema")
    ctx.require(type(schema["version"]) is int, f"{kind}.json schema 版本应为整数")
    return document


def _stored_row(ctx, kind, expected, fields, identity):
    path = ctx.state / f"{kind}.json"
    document = _state_document(ctx, path.read_bytes(), kind)
    rows = document.get("data")
    row = _only_row(ctx, rows, "id", expected["id"], f"{kind}.json")
    scope = tuple(item["id"] for item in rows if isinstance(item, dict)
                  and item.get(identity) == expected[identity])
    ctx.require(expected["id"] in scope, f"{kind}.json 的记录归属发生变化")
    _require_fields(ctx, row, {field: expected[field] for field in fields}, f"{kind}.json")
    return document["__multiccSchema"]["version"], row, scope


def _stored_records(ctx, directory, session):
    return (
        _stored_row(ctx, "directories", directory, DIRECTORY_FIELDS, "path"),
        _stored_row(
            ctx, "sessions", session, (*_session_fields(session), "kind", "createdAt"), "dirId",
        ),
    )


def _patch_session(ctx, session, patch):
    path = f"/api/sessions/{quote(session['id'], safe='')}"
    reply = _request(ctx, "PATCH", path, body=patch)
    ctx.require(isinstance(reply, dict), "会话配置更新应返回记录对象")
    _require_fields(ctx, reply, {"id": session["id"], **patch}, "会话更新")
    return {**session, **patch}


def _sqlite_task(ctx, directory, session, task_id):
    path = ctx.state / "task-shells.sqlite"
    with closing(sqlite3.connect(str(path), timeout=5)) as db:
        db.execute("PRAGMA query_only = ON")
        version, = db.execute("PRAGMA user_version").fetchone()
        task_rows = db.execute("SELECT id, body FROM shell_records WHERE kind='task'").fetchall()
        marker_rows = db.execute(
            "SELECT body FROM shell_records WHERE kind='task-first:indexed' AND id=?",
            (task_id,),
        ).fetchall()
    ctx.require(version > 0, "任务 SQLite 库缺少持久化 schema 版本")
    task_scope = []
    for key, raw in task_rows:
        task = json.loads(raw)
        if key == task_id or task.get("sessionId") == session["id"]:
            task_scope.append((key, task))
    ctx.require(len(task_scope) == 1 and task_scope[0][0] == task_id,
                "同一会话的任务采用必须只产生一条 SQLite 任务记录")
    task = task_scope[0][1]
    _require_fields(ctx, task, {
        "id": task_id,
        "dirId": directory["id"],
        "sessionId": session["id"],
        "title": session["label"],
    }, "SQLite 任务记录")
    ctx.require(len(marker_rows) == 1, "SQLite 任务缺少唯一的已索引标记")
    marker = json.loads(marker_rows[0][0])
    _require_fields(ctx, marker, {"taskId": task_id, "sessionId": session["id"], "version": 1},
                    "SQLite 任务索引标记")
    return version, task["createdAt"], marker["version"]


def _backup_paths(primary):
    return [primary.with_name(f"{primary.name}.bak{index}") for index in range(1, 4)]


def _backup_bytes(primary):
    return tuple(path.read_bytes() if path.exists() else None for path in _backup_paths(primary))


def _journal_recovery(ctx):
    ctx.gateway()
    removed_dir = _create_directory(ctx, "journal-removed")
    retained_dir = _create_directory(ctx, "journal-retained")
    removed_session = _create_session(ctx, removed_dir, {
        "label": "待日志删除的会话",
        "cli": "codex",
        "kind": "terminal",
        "rolePrompt": "待恢复的目录级联",
    })
    retained_session = _create_session(ctx, retained_dir, {
        "label": "日志恢复后保留的会话",
        "cli": "codex",
        "kind": "terminal",
        "rolePrompt": "无关记录保持原值",
    })
    _read_public(ctx, removed_dir, removed_session)
    _read_public(ctx, retained_dir, retained_session)

    # Stop the real process before staging the disk state at a torn commit.
    # Context.restart() will call this handle's idempotent stop() again.
    ctx.current_gateway.stop()
    paths = {kind: ctx.state / f"{kind}.json" for kind in ("directories", "sessions")}
    original = {kind: path.read_bytes() for kind, path in paths.items()}
    documents = {kind: _state_document(ctx, raw, kind) for kind, raw in original.items()}
    target_id = removed_dir["id"]
    directory_rows = documents["directories"]["data"]
    session_rows = documents["sessions"]["data"]
    _only_row(ctx, directory_rows, "id", target_id, "停机后的目录表")
    _only_row(ctx, session_rows, "id", removed_session["id"], "停机后的会话表")
    expected = {
        "directories": [row for row in directory_rows if row.get("id") != target_id],
        "sessions": [row for row in session_rows if row.get("dirId") != target_id],
    }
    ctx.require(
        len(expected["sessions"]) < len(session_rows)
        and all(row.get("id") != removed_session["id"] for row in expected["sessions"]),
        "日志目标快照应移除待删目录关联的会话",
    )

    tx_id = "acceptance-01-torn-directory-delete"
    journal = ctx.state / ".journal" / f"tx-{tx_id}.json"
    ctx.require(not journal.exists(), "隔离数据根应尚无该验收日志")
    files = [
        {"path": str(path), "kind": kind, "schemaVersion": 1, "payload": expected[kind]}
        for kind, path in paths.items()
    ]
    write_json(journal, {
        "__multiccSchema": {"kind": "state-tx-journal", "version": 1},
        "data": {"id": tx_id, "kind": "delete-directory", "ts": 1, "files": files},
    })
    # Only the first primary reached disk. Match the backup rotation that
    # happened before its replacement and leave the sessions primary intact.
    directory_primary = paths["directories"]
    directory_backups = _backup_paths(directory_primary)
    for source, destination in reversed(list(zip(directory_backups, directory_backups[1:]))):
        if source.exists():
            source.replace(destination)
    directory_backups[0].write_bytes(original["directories"])
    write_json(directory_primary, {**documents["directories"], "data": expected["directories"]})
    preapplied = directory_primary.read_bytes()
    expected_backups = {"directories": _backup_bytes(directory_primary)}
    prior_session_backups = _backup_bytes(paths["sessions"])
    expected_backups["sessions"] = (
        original["sessions"],
        prior_session_backups[0] if prior_session_backups[0] is not None else prior_session_backups[1],
        prior_session_backups[1] if prior_session_backups[1] is not None else prior_session_backups[2],
    )
    ctx.require(paths["sessions"].read_bytes() == original["sessions"],
                "部分提交夹具应保留会话主文件的旧内容")
    ctx.event("journal-recovery-fixture", path=str(journal), directoryId=target_id,
              sessionId=removed_session["id"], preapplied="directories")

    removed_path = f"/api/sessions/{quote(removed_session['id'], safe='')}"
    for boot in ("首次恢复", "再次重启"):
        ctx.restart()
        dirs = _request(ctx, "GET", "/api/directories")
        ctx.require(isinstance(dirs, list) and all(row.get("id") != target_id for row in dirs),
                    f"{boot}后公开目录列表应移除目标目录")
        missing = _request(ctx, "GET", removed_path, status=404)
        ctx.require(isinstance(missing, dict) and missing.get("error") == "Session not found",
                    f"{boot}后公开会话接口应确认关联会话已删除")
        _read_public(ctx, retained_dir, retained_session)
        for kind, primary in paths.items():
            recovered = _state_document(ctx, primary.read_bytes(), kind)
            ctx.require(recovered.get("data") == expected[kind],
                        f"{boot}后 {kind} 表应等于日志记录的完整目标快照")
            ctx.require(_backup_bytes(primary) == expected_backups[kind],
                        f"{boot}后 {kind} 备份应分别遵守跳过已应用写入和单次轮转")
        ctx.require(directory_primary.read_bytes() == preapplied,
                    f"{boot}后已应用的目录主文件应逐字节相同")
        ctx.require(not journal.exists() and not list((journal.parent / "broken").glob(
            f"{journal.name}.*"
        )), f"{boot}后已完成的日志应清理且未被隔离")


def run(ctx):
    with ctx.case("state-write-read"):
        ctx.gateway()
        directory = _create_directory(ctx, "round-trip")
        session = _create_session(ctx, directory, {
            "label": "初始会话 🐾",
            "cli": "codex",
            "kind": "terminal",
            "rolePrompt": "隔离环境的原始配置",
        })
        patch = {"label": "已保存的会话 🐾", "rolePrompt": "持久的会话配置", "autoCommit": False}
        session = _patch_session(ctx, session, patch)
        _read_public(ctx, directory, session)
        saved = _stored_records(ctx, directory, session)

        _patch_session(ctx, session, patch)
        duplicate = _request(ctx, "POST", "/api/directories", status=400, body={
            "name": "重复登记的别名",
            "path": directory["path"],
        })
        ctx.require(
            isinstance(duplicate, dict) and duplicate.get("code") == "invalid"
            and "重复" in duplicate.get("error", ""),
            "同一路径重复登记应被拒绝",
        )
        path = f"/api/sessions/{quote(session['id'], safe='')}"
        refusal = _request(ctx, "PATCH", path, status=400, body={
            "label": "这个标签不能部分保存",
            "rolePrompt": "x" * 40001,
        })
        ctx.require(
            isinstance(refusal, dict) and refusal.get("error") == "rolePrompt too long (max 40000)",
            "超长配置应拒绝整次更新",
        )
        try:
            import fcntl
        except ImportError:
            ctx.block("实际文件锁冲突用例需要 POSIX flock")
        lock = ctx.state / "sessions.json.lock"
        patch = {"label": "解除锁后才能保存", "autoCommit": False}
        with lock.open("r+b") as held:
            fcntl.flock(held.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            refusal = _request(ctx, "PATCH", path, status=409, body=patch)
            ctx.require(
                isinstance(refusal, dict)
                and refusal.get("error") == "session state changed concurrently",
                "竞争进程持有写锁时，公开接口应报告存储冲突",
            )
        _read_public(ctx, directory, session)
        ctx.require(_stored_records(ctx, directory, session) == saved,
                    "重复登记、校验失败和写锁冲突后，原记录、版本和记录数量必须完整")
        session = _patch_session(ctx, session, patch)
        _read_public(ctx, directory, session)
        saved = _stored_records(ctx, directory, session)

        ctx.restart()
        _read_public(ctx, directory, session)
        ctx.require(_stored_records(ctx, directory, session) == saved,
                    "重启后必须保留相同的目录、会话、schema 版本和字段")

    with ctx.case("sqlite-replay-restart"):
        ctx.gateway()
        directory = _create_directory(ctx, "sqlite-replay")
        request = {
            "label": "SQLite 持久任务 🐾",
            "cli": "codex",
            "kind": "chat",
            "rolePrompt": "SQLite 任务关联的会话配置",
            "clientMsgId": "acceptance-01-task-replay",
        }
        session = _create_session(ctx, directory, request)
        task_id = session.get("taskId")
        ctx.require(isinstance(task_id, str) and bool(task_id), "计划会话创建应返回任务 ID")
        _require_fields(ctx, session, {"taskBoundTaskId": task_id}, "任务采用")
        _read_public(ctx, directory, session)
        sql_saved = _sqlite_task(ctx, directory, session, task_id)
        json_saved = _stored_records(ctx, directory, session)

        ctx.restart()
        _read_public(ctx, directory, session)
        ctx.require(_sqlite_task(ctx, directory, session, task_id) == sql_saved,
                    "重启后 SQLite 任务的创建时间和版本必须相同")
        replay = _create_session(ctx, directory, request)
        _require_fields(ctx, replay, {"id": session["id"], "taskId": task_id,
                                      "createdAt": session["createdAt"]}, "重复任务采用")
        refusal = _request(
            ctx, "POST", _directory_sessions_path(directory), status=409,
            body={**request, "label": "同一请求 ID 的冲突配置"},
        )
        ctx.require(isinstance(refusal, dict) and "clientMsgId" in refusal.get("error", ""),
                    "复用请求 ID 写入不同配置应返回可识别的冲突")
        _read_public(ctx, directory, session)
        ctx.require(_sqlite_task(ctx, directory, session, task_id) == sql_saved,
                    "重复请求和冲突请求后 SQLite 仅有原任务与索引记录")
        ctx.require(_stored_records(ctx, directory, session) == json_saved,
                    "重复任务采用不能复制会话或改变既有目录与会话记录")

    with ctx.case("journal-recovery"):
        _journal_recovery(ctx)

    with ctx.case("sqlite-owner-cas", covers=("sqlite-replay-restart",)):
        def request(action, **fields):
            return {"op": "sessionWorkState", "input": {"action": action, **fields}}

        def update(session, category):
            return {"sessionId": session, "expectedVersion": 0, "category": category,
                    "pendingQuestion": None, "activeTurn": None}

        read = request("read", sessionId="persisted")
        initial, write, conflict, unaffected = exchange(ctx, "state-owner-before", [
            read,
            request("write", updates=[update("persisted", "fixture-category")]),
            request("write", updates=[update("must-rollback", "temporary"),
                                      update("persisted", "stale")]),
            request("read", sessionId="must-rollback"),
        ])
        saved = write["value"]["snapshots"][0]
        ctx.require(initial["value"]["exists"] is False and saved["version"] == 1
                    and saved["category"] == "fixture-category", "原生 SQLite owner 写入版本一")
        ctx.require(conflict["ok"] is False and unaffected["value"]["exists"] is False,
                    "过期版本导致整个写入批次回滚，先写入的记录也不可见")
        restored, = exchange(ctx, "state-owner-reopened", [read])
        ctx.require(restored["value"] == saved, "新启动的 SQLite owner 读回已提交的同一记录")
