"""Exercise chat history, usage and terminal turn ledgers through the standalone gateway."""

import json
import secrets
import shlex
import shutil
import sqlite3
import subprocess
import sys
from pathlib import Path
from contextlib import ExitStack, closing
from datetime import datetime, timezone
from http import client
from urllib.parse import quote, urlencode

from chat_scenarios import turn
from harness import HOST_ERRORS, RESPONSE_LIMIT, file_tail
from wire import WebSocket, chat, json_response, write_json

ROLE_USAGE = "/api/token-usage/by-role"
PROVIDER = "claude-official"
TURN_TOTALS = {"inputTokens": 11, "outputTokens": 7}
ROTATION_SESSION = "history-rotation"
SHARED_DIRECTORY = "08-shared-history"
SHARED_SOURCE = "history-source"
OUTSIDER = "history-outsider"
REMOTE_HEADERS = {"Host": "access.example.invalid"}


def _prepare(ctx):
    fixture = ctx.root / "claude-fixture"
    fixture.write_bytes((ctx.here / "fixtures" / "claude").read_bytes())
    fixture.chmod(0o700)
    write_json(ctx.state / "directories.json", [
        {"id": SHARED_DIRECTORY, "name": "08 shared history", "path": str(ctx.work), "baseBranch": "main"},
    ])
    write_json(ctx.state / "sessions.json", [
        {"id": session, "kind": "chat", "type": "gateway", "cwd": str(ctx.work), "cli": "claude"}
        for session in ("native", ROTATION_SESSION)
    ] + [
        {"id": session, "kind": "chat", "cli": "claude", "dirId": SHARED_DIRECTORY,
         "worktreePath": str(ctx.work / ".multicc-worktrees" / session), "workspaceState": "planned",
         "branch": f"multicc/{session}", "autoCommit": False}
        for session in (SHARED_SOURCE, OUTSIDER)
    ])
    ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(fixture)})


def _messages(ctx, body):
    rows = body.get("messages")
    ctx.require(isinstance(rows, list) and all(
        isinstance(row, dict) and isinstance(row.get("id"), str) and bool(row["id"])
        for row in rows
    ), "历史响应提供可追踪原始 ID 的消息数组")
    return [(row["id"], row.get("role"), row.get("content")) for row in rows]


def _history(ctx, *, session="native", archive=False):
    path = f"/api/sessions/{quote(session, safe='')}/history?limit=5"
    if archive:
        path += "&historyScope=archive"
    return _messages(ctx, json_response(ctx, "GET", path))


def _shown_history(ctx, peer):
    return _messages(ctx, peer.until("chat_history"))


def _assert_history(ctx, *, visible, archive, session="native"):
    ctx.require(_history(ctx, session=session) == visible, "普通分页返回预期可见消息及原始 ID")
    ctx.require(_history(ctx, session=session, archive=True) == archive, "归档仍返回原始消息及原始 ID")


def _history_cleanup(ctx):
    ctx.restart()
    original = _history(ctx)
    ctx.require([(role, content) for _, role, content in original] == [
        ("user", "history-fixture"),
        ("assistant", "fixture first"),
    ], "重启后 HTTP 读到真实回合的原始用户与助手消息")
    kept = original[1:]
    with chat(ctx) as peer:
        ctx.require(_shown_history(ctx, peer) == original, "重连的 WebSocket 重放同一批原始消息")
        peer.until("session_queue")
        peer.send({"type": "clear_history", "keep": 1})
        reset = peer.until("chat_history_reset")
        ctx.require(reset.get("displayOnly") is True and reset.get("keep") == 1
                    and reset.get("removedCount") == 1 and reset.get("retainedCount") == 1
                    and _messages(ctx, reset) == kept,
                    "显示清理报告移除一条并保留同一条助手消息")
        _assert_history(ctx, visible=kept, archive=original)

    ctx.restart()
    _assert_history(ctx, visible=kept, archive=original)
    with chat(ctx) as peer:
        ctx.require(_shown_history(ctx, peer) == kept, "重启后 WebSocket 只重放保留的助手消息")
        peer.until("session_queue")
        message_id = kept[0][0]
        path = _message_path("native", message_id)
        deleted = json_response(ctx, "DELETE", path)
        frame = peer.until("chat_msg_deleted", predicate=lambda row: row.get("id") == message_id)
        ctx.require(deleted.get("ok") is True and frame.get("displayOnly") is True
                    and frame.get("id") == message_id,
                    "实际删除请求和广播对应同一个原始可见消息 ID")
        duplicate = json_response(ctx, "DELETE", path, status=404)
        ctx.require(duplicate.get("error") == "message not found", "同一消息再次删除返回不存在")
        _assert_history(ctx, visible=[], archive=original)

    ctx.restart()
    _assert_history(ctx, visible=[], archive=original)


def _open_shell(ctx, session):
    shell = json_response(ctx, "POST", "/api/task-shells", {"sessionId": session})
    ctx.require(isinstance(shell.get("id"), str) and bool(shell["id"])
                and shell.get("sourceSessionId") == session, "任务壳应绑定指定的公开源会话")
    return shell


def _history_chat(ctx, session, shell=None, *, archive=False):
    params = {"session": session}
    if shell is not None:
        params["shell"] = shell
    if archive:
        params["historyScope"] = "archive"
    scope = f"shell-{shell}" if shell else "session"
    return WebSocket(ctx, "/ws/chat?" + urlencode(params), headers={"X-Access-Token": ctx.token},
                     label=f"{session}-{scope}-{'archive' if archive else 'visible'}")


def _source_messages(page, source):
    return [(row.get("sourceMessageId"), row.get("role"), row.get("content"))
            for row in page["messages"] if row.get("sourceSessionId") == source]


def _message_path(session, message):
    return f"/api/sessions/{quote(session, safe='')}/messages/{quote(message, safe='')}"


def _share_request(ctx, method, route, *, path=None, headers, body=None, status=200):
    # Share credentials belong to the synthetic client, outside the raw HTTP evidence recorder.
    fields = {"Accept": "application/json", **headers}
    if body is not None:
        fields["Content-Type"] = "application/json"
        body = json.dumps(body).encode("utf-8")
    connection = client.HTTPConnection("127.0.0.1", ctx.port, timeout=10)
    try:
        connection.request(method, path or route, body=body, headers=fields)
        response = connection.getresponse()
        payload = response.read(RESPONSE_LIMIT + 1)
        cookie = response.getheader("Set-Cookie", "").partition(";")[0]
    except (OSError, client.HTTPException, ValueError) as error:
        raise AssertionError(f"{method} {route} 请求失败（{type(error).__name__}）") from None
    finally:
        connection.close()
    ctx.event("history-share-http", evidence=True, method=method, route=route, status=response.status)
    ctx.require(len(payload) <= RESPONSE_LIMIT, f"{method} {route} 响应长度在限制内")
    try:
        value = json.loads(payload)
    except ValueError:
        raise AssertionError(f"{method} {route} 响应无法解析为 JSON") from None
    ctx.require(isinstance(value, dict), f"{method} {route} 返回 JSON 对象")
    code = value.get("code")
    if response.status == 503 and isinstance(code, str) and code in HOST_ERRORS:
        ctx.block(f"{method} {route} 缺少正式无 Node 路由")
    ctx.require(response.status == status, f"{method} {route} 应返回 HTTP {status}")
    return value, cookie


def _assert_share_cannot_delete(ctx, delete_path):
    owner = {**REMOTE_HEADERS, "X-Access-Token": ctx.token}
    password = "08-share-" + secrets.token_hex(16)
    share_path = f"/api/sessions/{SHARED_SOURCE}/share"
    created, _ = _share_request(ctx, "POST", share_path, headers=owner,
                                body={"access": "view", "password": password})
    token = created.get("token")
    ctx.require(created.get("ok") is True and created.get("access") == "view"
                and isinstance(token, str) and bool(token), "源会话签发真实只读分享")
    share_entry = f"/api/share/{quote(token, safe='')}"
    login, cookie = _share_request(ctx, "POST", "/api/share/:token/auth", path=share_entry + "/auth",
                                   headers=REMOTE_HEADERS, body={"password": password})
    ctx.require(login.get("ok") is True and cookie.startswith(f"multicc_share_{token}=")
                and bool(cookie.partition("=")[2]), "外部访问者获得仅限该会话分享的 Cookie")
    shared = {**REMOTE_HEADERS, "Cookie": cookie}
    entry, _ = _share_request(ctx, "GET", "/api/share/:token/entry", path=share_entry + "/entry", headers=shared)
    ctx.require(entry.get("sessionId") == SHARED_SOURCE and entry.get("access") == "view",
                "同一外部客户端可进入源会话的只读分享")
    denied, _ = _share_request(ctx, "DELETE", "/api/sessions/:id/messages/:messageId",
                               path=delete_path, headers=shared, status=403)
    ctx.require(denied.get("code") == "AUTH_REQUIRED", "仅有会话分享权限的外部客户端不能删除源消息")
    revoked, _ = _share_request(ctx, "DELETE", share_path + "/:token",
                                path=share_path + "/" + quote(token, safe=""), headers=owner)
    ctx.require(revoked.get("ok") is True, "验收使用的会话分享已撤销")


def _transcript(ctx, session):
    return ctx.state / "chat_history" / f"{session}.json"


def _history_files(ctx, sessions):
    paths = []
    for session in sessions:
        path = _transcript(ctx, session)
        paths.extend((path, path.parent / ".views" / path.name))
    return {path: path.read_bytes() if path.exists() else None for path in paths}


def _seed_shared_id(ctx, execution, task, message):
    ctx.require(execution.isascii() and all(char.isalnum() or char in "-_" for char in execution),
                "关联执行返回可用于独立历史文件的会话 ID")
    ctx.current_gateway.stop()
    path = _transcript(ctx, execution)
    ctx.require(not path.exists() or path.stat().st_size == 0, "关联执行的消息夹具只写入空历史")
    content = "08 linked execution retains this message"
    write_json(path, {"id": message, "role": "assistant", "content": content, "taskId": task,
                      "ts": int(datetime.now(timezone.utc).timestamp() * 1000)})
    ctx.restart()
    return [(message, "assistant", content)]


def _deletions_until_pong(ctx, peer):
    deletions = []
    peer.send({"type": "ping"})
    for _ in range(96):
        frame = peer.receive()
        if frame.get("type") == "pong":
            return deletions
        ctx.require(frame.get("type") != "__closed__", f"{peer.label} 在 pong 前保持连接")
        if frame.get("type") == "chat_msg_deleted":
            deletions.append(frame)
    raise AssertionError(f"{peer.label} 未返回用于截止读取的 pong")


def _link_task(ctx, shell, task):
    path = f"/api/task-shells/{quote(shell, safe='')}/links"
    json_response(ctx, "POST", path, {"taskId": task})


def _revoke_fixture_link(ctx, shell, task):
    # Keep an already attached watcher alive while removing one source from its scope.
    store = (ctx.state / "task-shells.sqlite").as_uri() + "?mode=rw"
    link = f"{shell}:{task}"
    with closing(sqlite3.connect(store, uri=True, timeout=5)) as db, db:
        removed = db.execute("""
            DELETE FROM shell_records WHERE kind='link' AND id=?
            AND json_extract(body, '$.shellId')=? AND json_extract(body, '$.taskId')=?
        """, (link, shell, task))
        ctx.require(removed.rowcount == 1, "隔离夹具仅解除副壳到源会话的一条真实链接")
        db.execute("""
            DELETE FROM shell_records WHERE kind='link-task' AND id=?
            AND json_extract(body, '$.linkId')=?
        """, (task, link))
    ctx.event("history-fixture-scope-revoked", shell=shell, task=task)


def _write_shell_turn(ctx, session, shell):
    with _history_chat(ctx, session, shell) as peer:
        peer.until("session_queue")
        receipt = json_response(ctx, "POST", f"/api/task-shells/{quote(shell, safe='')}/messages", {
            "text": session, "clientMsgId": f"08-{session}", "intent": "work",
        })
        ctx.require(receipt.get("sessionId") == session and bool(receipt.get("receiptId")),
                    f"{session} 的公开任务壳将回合投递给本会话")
        peer.until("stream_end")
    rows = _history(ctx, session=session)
    ctx.require([(role, content) for _, role, content in rows] == [
        ("user", session), ("assistant", "fixture first"),
    ], f"{session} 的真实回合有可用于删除请求的原始消息")
    return rows


def _shared_history_refresh(ctx):
    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("跨执行历史需要 Git 初始化真实任务工作区")
    ctx.command("08-shared-git-init", [git, "init", "--quiet", "-b", "main", "--template="])
    ctx.command("08-shared-git-baseline",
                [git, "-c", "commit.gpgSign=false", "commit", "--quiet", "--allow-empty", "-m", "Fixture"])
    source_shell = _open_shell(ctx, SHARED_SOURCE)
    shell = source_shell["id"]
    secondary_shell = _open_shell(ctx, OUTSIDER)["id"]
    ctx.require(shell != secondary_shell, "同项目提供两个独立任务壳")
    source_tasks = [task.get("id") for task in source_shell.get("tasks", []) if task.get("sessionId") == SHARED_SOURCE]
    ctx.require(len(source_tasks) == 1 and bool(source_tasks[0]), "副壳可通过真实任务 ID 关联公开源会话")
    source_task = source_tasks[0]
    original = _write_shell_turn(ctx, SHARED_SOURCE, shell)
    outsider_history = _write_shell_turn(ctx, OUTSIDER, secondary_shell)
    task = json_response(ctx, "POST", "/api/air/tasks", {
        "dirId": SHARED_DIRECTORY, "title": "08 linked execution", "cli": "claude",
        "clientMsgId": "08-linked-execution",
    })
    execution = task.get("sessionId")
    ctx.require(task.get("ok") is True and bool(task.get("taskId")) and isinstance(execution, str)
                and bool(execution) and execution not in (SHARED_SOURCE, OUTSIDER),
                "Air 应创建独立任务和独立执行会话")
    _link_task(ctx, shell, task["taskId"])
    _link_task(ctx, secondary_shell, source_task)
    _link_task(ctx, secondary_shell, task["taskId"])

    message = original[-1][0]
    linked_history = _seed_shared_id(ctx, execution, task["taskId"], message)
    delete_path = _message_path(SHARED_SOURCE, message)
    sessions = (SHARED_SOURCE, execution, OUTSIDER)
    with ExitStack() as sockets:
        source = sockets.enter_context(_history_chat(ctx, SHARED_SOURCE, shell))
        linked = sockets.enter_context(_history_chat(ctx, execution, shell))
        ordinary = sockets.enter_context(_history_chat(ctx, execution))
        archive = sockets.enter_context(_history_chat(ctx, execution, shell, archive=True))
        revoked = sockets.enter_context(_history_chat(ctx, execution, secondary_shell))
        for peer in (source, linked, archive, revoked):
            page = peer.until("chat_history")
            ctx.require(_source_messages(page, SHARED_SOURCE) == original
                        and _source_messages(page, execution) == linked_history,
                        f"{peer.label} 的初始合并历史可按来源区分相同原始 ID 的两条消息")
        ctx.require(_shown_history(ctx, ordinary) == linked_history, "B 的普通连接只读取自身历史")
        _revoke_fixture_link(ctx, secondary_shell, source_task)
        with _history_chat(ctx, execution, secondary_shell) as fresh:
            page = fresh.until("chat_history")
            ctx.require(not _source_messages(page, SHARED_SOURCE)
                        and _source_messages(page, execution) == linked_history
                        and _source_messages(page, OUTSIDER) == outsider_history,
                        "副壳解除 A 来源后仍允许 B 连接，并且新连接仅能读取剩余来源")

        before = _history_files(ctx, sessions)
        _assert_share_cannot_delete(ctx, delete_path)
        for session, expected in zip(sessions, (original, linked_history, outsider_history)):
            ctx.require(_history(ctx, session=session) == expected, f"拒绝删除后 {session} 的普通历史完整")
        ctx.require(_history_files(ctx, sessions) == before, "拒绝删除后各会话原始历史和 .views 文件字节不变")

        deleted = json_response(ctx, "DELETE", delete_path, headers=REMOTE_HEADERS)
        ctx.require(deleted.get("ok") is True, "源会话的逐条删除接受原始消息 ID")
        local_frames = _deletions_until_pong(ctx, source)
        ctx.require(len(local_frames) == 1 and local_frames[0].get("id") == message
                    and local_frames[0].get("displayOnly") is True and "sourceSessionId" not in local_frames[0],
                    "源会话仅收到一次原始删除帧")
        linked_frames = _deletions_until_pong(ctx, linked)
        ctx.require(len(linked_frames) == 1 and linked_frames[0].get("id") == message
                    and linked_frames[0].get("displayOnly") is True
                    and linked_frames[0].get("sourceSessionId") == SHARED_SOURCE,
                    "B 的已授权壳订阅仅收到一次标有 A 来源的跨执行删除帧")
        for peer in (ordinary, archive, revoked):
            ctx.require(not _deletions_until_pong(ctx, peer), f"{peer.label} 收到 pong 前无跨源删除帧")
        repeated = json_response(ctx, "DELETE", delete_path, headers=REMOTE_HEADERS, status=404)
        ctx.require(repeated.get("error") == "message not found", "再次删除源消息返回消息不存在")
        for peer in (source, linked, ordinary, archive, revoked):
            ctx.require(not _deletions_until_pong(ctx, peer), f"{peer.label} 未因重复删除收到帧")
        _assert_history(ctx, visible=original[:-1], archive=original, session=SHARED_SOURCE)
        _assert_history(ctx, visible=linked_history, archive=linked_history, session=execution)

    ctx.restart()
    _assert_history(ctx, visible=original[:-1], archive=original, session=SHARED_SOURCE)
    _assert_history(ctx, visible=linked_history, archive=linked_history, session=execution)
    ctx.require(_history(ctx, session=OUTSIDER) == outsider_history, "重启后副壳自身的会话历史完整")
    for archive, expected in ((False, original[:-1]), (True, original)):
        with _history_chat(ctx, execution, shell, archive=archive) as peer:
            page = peer.until("chat_history")
            ctx.require(_source_messages(page, SHARED_SOURCE) == expected
                        and _source_messages(page, execution) == linked_history,
                        f"重启后的 {peer.label} 按来源重放可见消息并保留执行会话的同 ID 消息")


def _rotation_record(ctx):
    document = json.loads((ctx.state / "sessions.json").read_bytes())
    rows = document.get("data") if isinstance(document, dict) else document
    ctx.require(isinstance(rows, list), "sessions.json 提供已落盘的会话记录")
    matches = [row for row in rows if isinstance(row, dict) and row.get("id") == ROTATION_SESSION]
    ctx.require(len(matches) == 1, "轮转会话在 sessions.json 内有唯一记录")
    return matches[0]


def _rotate(ctx, peer, *, reused):
    peer.send({"type": "clear_history", "preserveHistory": True})
    event = peer.until("native_context_rotated")
    checkpoint = event.get("checkpointId")
    ctx.require(isinstance(checkpoint, str) and bool(checkpoint)
                and event.get("historyPreserved") is True and event.get("reused") is reused,
                "保留历史的轮转返回 checkpoint ID 和预期复用状态")
    return checkpoint


def _context_rotation(ctx):
    session = ROTATION_SESSION
    first_prompt = "before-rotation"
    next_prompt = "after-rotation"
    with chat(ctx, session) as peer:
        peer.until("session_queue")
        turn(ctx, peer, first_prompt, expected="fixture first")
        original = _history(ctx, session=session)
        ctx.require([(role, content) for _, role, content in original] == [
            ("user", first_prompt), ("assistant", "fixture first"),
        ], "轮转前的真实回合有原始用户和助手消息")
        first_cli_id = _rotation_record(ctx).get("cliSessionId")
        ctx.require(isinstance(first_cli_id, str) and bool(first_cli_id), "首轮已分配原生 Claude 会话 ID")

        checkpoint = _rotate(ctx, peer, reused=False)
        _assert_history(ctx, visible=original, archive=original, session=session)
        ctx.require(_rotate(ctx, peer, reused=True) == checkpoint, "重复轮转复用待处理的同一个 checkpoint")
        _assert_history(ctx, visible=original, archive=original, session=session)

    pending = _rotation_record(ctx)
    handoff = pending.get("pendingCliHandoff") or {}
    rotated_cli_id = pending.get("cliSessionId")
    ctx.require(handoff.get("id") == checkpoint and handoff.get("status") == "pending"
                and isinstance(rotated_cli_id, str) and bool(rotated_cli_id) and rotated_cli_id != first_cli_id,
                "轮转落盘同一个待接收 checkpoint 和新的 Claude 会话 ID")

    ctx.restart()
    restored = _rotation_record(ctx)
    ctx.require(restored.get("pendingCliHandoff") == handoff and restored.get("cliSessionId") == rotated_cli_id,
                "重启恢复同一个待接收 checkpoint 与新会话 ID")
    _assert_history(ctx, visible=original, archive=original, session=session)
    with chat(ctx, session) as peer:
        ctx.require(_shown_history(ctx, peer) == original, "轮转后的连接完整重放首轮历史")
        peer.until("session_queue")
        turn(ctx, peer, next_prompt, expected="fixture first")

    applied = _rotation_record(ctx)
    ctx.require("pendingCliHandoff" in applied and applied["pendingCliHandoff"] is None
                and (applied.get("lastCliHandoff") or {}).get("id") == checkpoint
                and applied.get("cliSessionId") == rotated_cli_id,
                "新 Claude 进程完成回合后消费同一个 checkpoint 并保留新会话 ID")
    ctx.event("history-context-rotation-state", evidence=True, session=session, checkpointId=checkpoint,
              previousCliSessionId=first_cli_id, cliSessionId=rotated_cli_id)
    combined = _history(ctx, session=session)
    ctx.require(combined[:2] == original and [(role, content) for _, role, content in combined[2:]] == [
        ("user", next_prompt), ("assistant", "fixture first"),
    ] and len({ident for ident, _, _ in combined}) == 4, "两个回合按顺序各出现一次并保留四个消息 ID")
    ctx.require(_history(ctx, session=session, archive=True) == combined, "归档保留两个回合的完整历史")
    with chat(ctx, session) as peer:
        ctx.require(_shown_history(ctx, peer) == combined, "重连按相同顺序重放轮转前后的两个回合")


def _role_ledger(ctx, days):
    snapshot = json_response(ctx, "GET", ROLE_USAGE + "?session=native")
    main = snapshot.get("main") or {}
    by_provider = snapshot.get("mainByProvider") or []
    ctx.require(all(main.get(key) == count for key, count in TURN_TOTALS.items())
                and len(by_provider) == 1 and by_provider[0].get("providerId") == PROVIDER
                and all(by_provider[0].get(key) == count for key, count in TURN_TOTALS.items()),
                "真实回合的主角色快照按 Claude 供应商记录此次输入和输出")
    ledger = json_response(ctx, "GET", ROLE_USAGE)
    ctx.require(isinstance(ledger, dict) and len(ledger) == 1,
                "隔离运行仅在一个日期生成账本组")
    day, daily = next(iter(ledger.items()))
    totals = daily.get("main", {}).get(PROVIDER, {})
    ctx.require(day in days and totals.get("turns") == 1
                and all(totals.get(key) == count for key, count in TURN_TOTALS.items()),
                "当日主角色按供应商聚合一个真实回合及其用量")
    ctx.restart()
    ctx.require(json_response(ctx, "GET", ROLE_USAGE) == ledger,
                "重启后聚合账本完整读回且未重复计入")
    with chat(ctx) as peer:
        page = peer.until("chat_history")
        answers = [row for row in page["messages"] if row.get("role") == "assistant"]
        ctx.require(len(answers) == 1 and answers[0].get("content") == "fixture first",
                    "重连只重放唯一一条带用量的助手消息")
        usage = answers[0].get("usage") or {}
        ctx.require(usage.get("input_tokens") == TURN_TOTALS["inputTokens"]
                    and usage.get("output_tokens") == TURN_TOTALS["outputTokens"],
                    "WebSocket 重放的消息用量同角色账本一致")


def _global_usage_dedup(ctx):
    project = ctx.home / ".claude" / "projects" / "acceptance"
    project.mkdir(parents=True)
    record = {"timestamp": datetime.now(timezone.utc).isoformat(), "requestId": "unique-request",
              "type": "assistant", "message": {"id": "unique-request", "model": "claude-acceptance",
              "usage": {"input_tokens": 10, "output_tokens": 5,
                        "cache_creation_input_tokens": 2, "cache_read_input_tokens": 3}}}
    (project / "chat.jsonl").write_text((json.dumps(record) + "\n") * 2, encoding="utf-8")
    usage = json_response(ctx, "GET", "/api/token-usage/global?refresh=1")
    values = usage["windows"]["all"]["claude-acceptance"]
    expected = {"inputTokens": 10, "outputTokens": 5, "cacheWrite": 2, "cacheRead": 3, "msgs": 1}
    ctx.require(all(values[key] == value for key, value in expected.items()),
                "全局用量对同一模型的重复 CLI 记录只计入一次")


def _tmux(ctx, *args, allowed=(0,)):
    result = subprocess.run(ctx.sandbox([ctx.bin / "tmux", *args]), cwd=ctx.work, env=ctx.env,
                            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=6)
    ctx.event("terminal-tmux", evidence=True, argv=args, exitCode=result.returncode, output=result.stdout.strip())
    if result.returncode not in allowed:
        raise AssertionError(f"tmux {args[0]} 退出 {result.returncode}: {result.stderr.strip()}")
    return result.stdout.strip()


def _terminal_request(ctx, method, path, body=None, *, status=200):
    response = ctx.http(method, path, body)
    if response.status != status and response.status in (404, 501):
        ctx.block(f"{method} {path} 缺少正式 Rust 终端入口")
    if response.status == 500 and path.endswith("/turn-ledger") and ctx.current_gateway is not None:
        if "turn ledger: host port unavailable" in file_tail(ctx.current_gateway.log):
            ctx.block("turn-ledger 仍由兼容宿主处理，独立网关未接通原生账本")
    ctx.require(response.status == status, f"{method} {path} 应返回 {status}，实际 {response.status}: {response.text[:300]}")
    return response.json()


def _terminal_fixture(ctx):
    tmux = shutil.which("tmux", path="/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin")
    git = ctx.bin / "git"
    if not tmux or not git.is_file():
        ctx.block("终端账本场景需要宿主 tmux 和隔离 Git")
    markers = ctx.root / "terminal-08"
    markers.mkdir()
    q = shlex.quote
    real_tmux = f"{q(tmux)} -f /dev/null -S {q(str(ctx.root / 't'))}"
    broken_spawn = markers / "broken-spawn"
    broken_spawn.write_text(f"#!{markers / 'absent-interpreter'}\n", encoding="utf-8")
    broken_spawn.chmod(0o700)
    launcher = markers / "tmux"
    launcher.write_text(
        "#!/bin/sh\n"
        f"if [ \"$1\" = new-session ] && [ -f {q(str(markers / 'fail-spawn'))} ]; then\n"
        "    for arg in \"$@\"; do\n"
        "        case \"$arg\" in MULTICC_TURN_HOOK_EPOCH=*)\n"
        f"            printf '%s\\n' \"${{arg#*=}}\" > {q(str(markers / 'failed-epoch'))};;\n"
        "        esac\n"
        "    done\n"
        f"    exec {q(str(broken_spawn))} 2> {q(str(markers / 'failed-spawn-stderr'))}\n"
        "fi\n"
        f"exec {real_tmux} \"$@\"\n",
        encoding="utf-8",
    )
    launcher.chmod(0o700)
    ctx.expose("tmux", launcher)
    ctx.cleanup.callback(_tmux, ctx, "kill-server", allowed=(0, 1))

    cli_source = markers / "codex.py"
    cli_source.write_bytes((ctx.here / "fixtures" / "08-terminal-codex.py").read_bytes())
    codex = markers / "codex"
    command = (sys.executable, str(cli_source), str(markers), ctx.config["gateway"])
    codex.write_text(f"#!/bin/sh\nexec {shlex.join(command)} \"$@\"\n", encoding="utf-8")
    codex.chmod(0o700)
    ctx.expose("codex", codex)

    project = ctx.work / "terminal-08"
    project.mkdir()
    ctx.command("08-terminal-git-init", [git, "init", "--quiet", "-b", "main", "--template="], cwd=project)
    ctx.command("08-terminal-git-base",
                [git, "-c", "commit.gpgSign=false", "commit", "--quiet", "--allow-empty", "-m", "Terminal fixture"],
                cwd=project)
    ctx.gateway()
    directory = _terminal_request(ctx, "POST", "/api/directories", {"name": "08 terminal", "path": str(project)})
    return markers, directory["id"]


def _terminal_session(ctx, fixture, label):
    markers, directory = fixture
    route = f"/api/directories/{quote(directory, safe='')}/sessions"
    record = _terminal_request(ctx, "POST", route, {"kind": "terminal", "cli": "codex", "label": label})
    session = record["id"]
    path = f"/api/sessions/{quote(session, safe='')}"
    _terminal_request(ctx, "GET", f"{path}/turn-ledger")
    return markers / session, session, path, f"=multicc-{session}"


def _start_terminal(ctx, markers, path, *, after=0):
    start = _terminal_request(ctx, "POST", f"{path}/restart", {})
    ctx.require(start.get("ok") is True, "真实终端重启接线成功启动 CLI")

    def confirmed():
        launch = _terminal_request(ctx, "GET", f"{path}/turn-ledger").get("launch") or {}
        epoch = launch.get("epoch")
        return epoch if type(epoch) is int and epoch > after else None

    epoch = ctx.wait(confirmed, "原生账本确认 Codex 启动 epoch", timeout=8, unavailable=after == 0)
    ctx.wait(lambda: (markers / f"ready-{epoch}").is_file(), "真实 Codex pane 启动记录", timeout=5)
    ctx.event("terminal-cli-ready", evidence=True, epoch=epoch, marker=f"{markers.name}/ready-{epoch}")
    return epoch


def _pane(ctx, target):
    return _tmux(ctx, "display-message", "-p", "-t", f"{target}:",
                 "#{pane_id} #{pane_pid} #{pane_dead}", allowed=(0, 1)).split()


def _send_terminal(ctx, target, instruction):
    pane = f"{target}:"
    _tmux(ctx, "send-keys", "-t", pane, "-l", instruction, ";", "send-keys", "-t", pane, "Enter")


def _terminal_snapshot(ctx, path, epoch, turn, ownership, *, boundary=None):
    def matching():
        ledger = _terminal_request(ctx, "GET", f"{path}/turn-ledger")
        launch = ledger.get("launch") or {}
        current = ledger.get("snapshot") or {}
        if (launch.get("epoch") == current.get("epoch") == epoch and current.get("turnId") == turn
                and current.get("ownership") == ownership and current.get("boundary") == boundary):
            return ledger
        return None

    return ctx.wait(matching, f"终端 epoch {epoch} 的 {turn} 回合达到 {ownership}", timeout=8)


def _terminal_failed_restart(ctx, fixture):
    markers, _, path, target = _terminal_session(ctx, fixture, "08 terminal restart")
    old_epoch = _start_terminal(ctx, markers, path)
    old_pane = _pane(ctx, target)
    ctx.require(len(old_pane) == 3 and old_pane[-1] == "0", "旧 epoch 对应真实存活的 tmux pane")
    _send_terminal(ctx, target, "prompt:old-turn")
    _terminal_snapshot(ctx, path, old_epoch, "old-turn", "running")
    _send_terminal(ctx, target, "complete:old-turn")
    _terminal_snapshot(ctx, path, old_epoch, "old-turn", "yielding", boundary="completed")
    _send_terminal(ctx, target, "exit")
    old = _terminal_snapshot(ctx, path, old_epoch, "old-turn", "ended", boundary="completed")

    root = fixture[0]
    gate = root / "fail-spawn"
    gate.touch()
    try:
        failed = _terminal_request(ctx, "POST", f"{path}/restart", {}, status=500)
    finally:
        gate.unlink()
    failed_marker = root / "failed-epoch"
    stderr = root / "failed-spawn-stderr"
    ctx.require(bool(failed.get("error")) and failed_marker.is_file() and stderr.is_file() and stderr.stat().st_size > 0,
                "重启进入 tmux 创建阶段，执行缺少解释器的启动夹具时实际失败")
    failed_epoch = int(failed_marker.read_text(encoding="utf-8").strip())
    ctx.event("terminal-spawn-refused", evidence=True, epoch=failed_epoch, priorEpoch=old_epoch,
              stderr=f"{root.name}/{stderr.name}")
    after = _pane(ctx, target)
    ctx.require(failed_epoch > old_epoch and not (markers / f"ready-{failed_epoch}").exists()
                and (not after or after == [*old_pane[:2], "1"]),
                "失败候选预留了新 epoch，但没有确认 Codex 进程或创建 pane")
    ctx.require(_terminal_request(ctx, "GET", f"{path}/turn-ledger") == old,
                "启动失败后仍返回旧的已确认 launch 与已结束快照")
    rpc_starts = root / "rpc-starts"
    for method in ("GET", "POST"):
        denied = _terminal_request(ctx, method, f"{path}/turn-hooks/codex-trust",
                                   {} if method == "POST" else None, status=409)
        ctx.require(denied.get("error") == "not a launched codex terminal" and not rpc_starts.exists(),
                    f"{method} 拒绝把失败候选用作 Codex trust 的启动记录，RPC 子进程未创建")

    epoch = _start_terminal(ctx, markers, path, after=failed_epoch)
    ctx.require(epoch > failed_epoch, "下一次真实启动确认比旧启动及失败候选都高的 epoch")
    _send_terminal(ctx, target, "prompt:recovered-turn")
    active = _terminal_snapshot(ctx, path, epoch, "recovered-turn", "running")
    stale_files = []
    for earlier in (old_epoch, failed_epoch):
        turn = f"stale-{earlier}"
        _send_terminal(ctx, target, f"prompt:{turn}:{earlier}")
        marker = markers / f"hook-{turn}"
        filename = ctx.wait(lambda: marker.read_text(encoding="utf-8") if marker.is_file() else None,
                            f"原生 hook 工具提交旧 epoch {earlier}", timeout=5)
        stale_files.append(ctx.state / "turn-hooks" / "spool" / markers.name / filename)
        ctx.event("terminal-stale-hook-published", evidence=True, epoch=earlier, filename=filename)
    ctx.require(_terminal_request(ctx, "GET", f"{path}/turn-ledger") == active,
                "恢复后账本只接受已确认的新 epoch，旧启动和失败候选的 hook 不会覆盖它")
    ctx.require(all(not path.exists() for path in stale_files), "旧 epoch 的真实 hook 文件已被扫描")
    _send_terminal(ctx, target, "exit")
    _terminal_snapshot(ctx, path, epoch, "recovered-turn", "ended", boundary="unknown-interruption")


def _terminal_tmux_lifecycle(ctx, fixture):
    markers, session, path, target = _terminal_session(ctx, fixture, "08 tmux lifecycle")
    epoch = _start_terminal(ctx, markers, path)
    pane = _pane(ctx, target)
    ctx.require(len(pane) == 3 and pane[-1] == "0", "真实 tmux pane 已启动且存活")
    _send_terminal(ctx, target, "prompt:attached-turn")
    active = _terminal_snapshot(ctx, path, epoch, "attached-turn", "running")

    def clients():
        return _tmux(ctx, "list-clients", "-t", target, "-F", "#{client_pid}", allowed=(0, 1)).splitlines()

    before = ctx.wait(clients, "Rust 网关的原始 tmux attach 客户端", timeout=5, unavailable=True)
    _tmux(ctx, "detach-client", "-s", target)
    ctx.wait(lambda: not clients(), "旧 tmux attach 客户端断开", timeout=5)
    ctx.require(_pane(ctx, target) == pane and _terminal_request(ctx, "GET", f"{path}/turn-ledger") == active,
                "仅断开 attach 后，原 pane 与回合的 epoch、运行状态均保持")

    try:
        connection = WebSocket(ctx, "/?" + urlencode({"id": session}), headers={"X-Access-Token": ctx.token},
                               label="08-terminal-reattach")
    except AssertionError as error:
        if str(error).startswith(("WebSocket upgrade failed: HTTP/1.1 404 ",
                                  "WebSocket upgrade failed: HTTP/1.1 501 ")):
            ctx.block("等待独立网关接通终端 WebSocket 的 tmux 重接入口")
        raise
    with connection:
        ctx.wait(lambda: set(clients()) - set(before), "重接创建新的 tmux attach 客户端", timeout=8)
        ctx.require(_pane(ctx, target) == pane and _terminal_request(ctx, "GET", f"{path}/turn-ledger") == active,
                    "重接仍使用原 pane，未升 epoch 或结账")
        _tmux(ctx, "kill-session", "-t", target)
        ctx.wait(lambda: not _pane(ctx, target), "tmux 确认目标 pane 已销毁", timeout=5)
        _terminal_snapshot(ctx, path, epoch, "attached-turn", "ended", boundary="unknown-interruption")


def _terminal_turn_ledger(ctx, fixture):
    markers, session, path, target = _terminal_session(ctx, fixture, "08 terminal ledger")
    epoch = _start_terminal(ctx, markers, path)
    _send_terminal(ctx, target, "prompt:ledger-turn")
    _terminal_snapshot(ctx, path, epoch, "ledger-turn", "running")
    _send_terminal(ctx, target, "complete:ledger-turn")
    _terminal_snapshot(ctx, path, epoch, "ledger-turn", "yielding", boundary="completed")
    _send_terminal(ctx, target, "exit")
    _terminal_snapshot(ctx, path, epoch, "ledger-turn", "ended", boundary="completed")
    spool_dir = ctx.state / "turn-hooks" / "spool" / session
    remaining = list(spool_dir.glob("*.json")) if spool_dir.is_dir() else []
    ctx.require(not remaining, f"turn-hook spool 已被确认清理: {remaining}")


def _terminal_claude_settings_merge(ctx, fixture):
    markers, directory = fixture
    claude_dir = ctx.home / ".claude"
    claude_dir.mkdir(parents=True, exist_ok=True)
    base_settings = {
        "customSetting": "preserve-08",
        "hooks": {
            "Stop": [{"hooks": [{"type": "command", "command": "/bin/echo custom-stop", "timeout": 5}]}]
        },
    }
    write_json(claude_dir / "settings.json", base_settings)

    claude_bin = markers / "claude-terminal-08"
    claude_bin.write_text(
        f"#!{sys.executable}\n"
        "import os, sys, time\n"
        "for line in sys.stdin:\n"
        "    if line.strip() == 'exit': break\n",
        encoding="utf-8",
    )
    claude_bin.chmod(0o700)
    ctx.expose("claude", claude_bin)

    route = f"/api/directories/{quote(directory, safe='')}/sessions"
    record = _terminal_request(ctx, "POST", route, {"kind": "terminal", "cli": "claude", "label": "08 claude merge"})
    sid = record["id"]
    path = f"/api/sessions/{quote(sid, safe='')}"
    for _ in range(2):
        res = _terminal_request(ctx, "POST", f"{path}/restart", {})
        ctx.require(res.get("ok") is True, "Claude 终端重启成功")
    merged_path = ctx.state / "turn-hooks" / "settings" / f"{sid}.json"
    ctx.require(merged_path.is_file(), f"已生成合并后的 Claude settings: {merged_path}")
    merged = json.loads(merged_path.read_text(encoding="utf-8"))
    ctx.require(merged.get("customSetting") == "preserve-08", "自定义字段被保留")
    stop_hooks = merged.get("hooks", {}).get("Stop") or []
    commands = [h.get("command", "") for g in stop_hooks for h in (g.get("hooks") or [])]
    ctx.require("/bin/echo custom-stop" in commands, f"原有自定义 hook 被保留: {commands}")
    multicc_hooks = [c for c in commands if "multicc-turn-hook" in c]
    ctx.require(len(multicc_hooks) == 1, f"MultiCC hook 只追加一次: {multicc_hooks}")
    ctx.event("terminal-claude-settings-merge", evidence=True, settings=str(merged_path), stopCommands=commands)


def _terminal_codex_trust_suite(ctx, fixture):
    markers, directory = fixture
    hook_cmd = str((ctx.state / "turn-hooks" / "bin" / "multicc-turn-hook").resolve())
    (markers / "hook-cmd").write_text(hook_cmd, encoding="utf-8")

    providers_path = ctx.state / "providers.json"
    existing = json.loads(providers_path.read_text(encoding="utf-8")) if providers_path.is_file() else []
    providers = [p for p in existing if p.get("id") != "08-codex-managed"]
    providers.append({
        "id": "08-codex-managed",
        "appType": "codex",
        "name": "08 Managed Codex",
        "settingsConfig": {"config": "model = \"o3\"\n", "auth": {}},
    })
    write_json(providers_path, providers)

    route = f"/api/directories/{quote(directory, safe='')}/sessions"
    record = _terminal_request(ctx, "POST", route, {
        "kind": "terminal", "cli": "codex", "label": "08 codex managed", "provider": "08-codex-managed"
    })
    sid = record["id"]
    path = f"/api/sessions/{quote(sid, safe='')}"
    epoch = _start_terminal(ctx, markers / sid, path)
    rpc_log = markers / "rpc-starts"
    if rpc_log.exists():
        rpc_log.unlink()

    before = _terminal_request(ctx, "GET", f"{path}/turn-hooks/codex-trust")
    ctx.require(before.get("state") == "untrusted" and before.get("total") == 1, f"初始 trust 为 untrusted: {before}")
    after = _terminal_request(ctx, "POST", f"{path}/turn-hooks/codex-trust", {})
    ctx.require(after.get("state") == "trusted" and after.get("trusted") == 1, f"POST 后变为 trusted: {after}")
    rows = rpc_log.read_text(encoding="utf-8").splitlines()
    ctx.require(len(rows) >= 2 and all("\tA\t" in r for r in rows), f"RPC 由原夹具 A 执行: {rows}")
    return sid, path, epoch, rpc_log


def _terminal_codex_executable_binding(ctx, fixture, managed):
    markers, _ = fixture
    sid, path, epoch, rpc_log = managed
    bin_b = markers / "codex-b"
    cli_source = markers / "codex.py"
    cmd_b = (sys.executable, str(cli_source), str(markers), ctx.config["gateway"])
    bin_b.write_text(
        f"#!/bin/sh\nMULTICC_08_CODEX_TAG=B exec {shlex.join(cmd_b)} \"$@\"\n",
        encoding="utf-8",
    )
    bin_b.chmod(0o700)
    ctx.expose("codex", bin_b)
    ctx.restart()
    before_count = len(rpc_log.read_text(encoding="utf-8").splitlines()) if rpc_log.is_file() else 0
    for method in ("GET", "POST"):
        res = _terminal_request(ctx, method, f"{path}/turn-hooks/codex-trust", {} if method == "POST" else None)
        ctx.require(res.get("state") == "trusted", f"跨网关重开后 {method} 仍成功: {res}")
    rows = rpc_log.read_text(encoding="utf-8").splitlines()[before_count:]
    ctx.require(len(rows) >= 2 and all("\tA\t" in r for r in rows) and not any("\tB\t" in r for r in rows),
                f"重开后即使 PATH 指向 B，RPC 仍绑定原夹具 A: {rows}")
    # Restore codex A for subsequent cases.
    ctx.expose("codex", markers / "codex")


def _terminal_codex_trust_without_lease(ctx, fixture):
    markers, directory = fixture
    rpc_log = markers / "rpc-starts"
    before = len(rpc_log.read_text(encoding="utf-8").splitlines()) if rpc_log.is_file() else 0
    _, sid, path, _ = _terminal_session(ctx, fixture, "08 default codex")
    _start_terminal(ctx, markers / sid, path)
    for target in (path, "/api/sessions/unknown-lease-08"):
        for method in ("GET", "POST"):
            denied = _terminal_request(ctx, method, f"{target}/turn-hooks/codex-trust",
                                       {} if method == "POST" else None, status=409)
            ctx.require(denied.get("error") == "not a launched codex terminal", f"无 lease 拒绝 409: {denied}")
    after = len(rpc_log.read_text(encoding="utf-8").splitlines()) if rpc_log.is_file() else 0
    ctx.require(after == before, "无 lease 拒绝路径不得启动 app-server RPC")


def _terminal_codex_trust_changed_identity(ctx, fixture, managed):
    markers, _ = fixture
    sid, path, epoch, rpc_log = managed
    before = len(rpc_log.read_text(encoding="utf-8").splitlines()) if rpc_log.is_file() else 0
    stale = ctx.http("GET", f"{path}/turn-hooks/codex-trust", headers={"X-Multicc-Launch-Epoch": str(epoch - 1)})
    ctx.require(stale.status in (403, 409), f"旧 epoch 证明被拒绝: {stale.status} {stale.text[:200]}")

    # Replace managed home directory (new inode) and verify 403 before RPC.
    leases = json.loads((ctx.state / "turn-hooks" / "codex-leases.json").read_text(encoding="utf-8"))
    home = Path(leases[sid]["managedHome"])
    moved = home.with_name(home.name + "-moved")
    home.rename(moved)
    home.mkdir()
    try:
        for method in ("GET", "POST"):
            res = ctx.http(method, f"{path}/turn-hooks/codex-trust", {} if method == "POST" else None)
            ctx.require(res.status in (403, 409), f"替换受管 home 后 {method} 拒绝: {res.status} {res.text[:200]}")
    finally:
        shutil.rmtree(home, ignore_errors=True)
        moved.rename(home)
    after = len(rpc_log.read_text(encoding="utf-8").splitlines()) if rpc_log.is_file() else 0
    ctx.require(after == before, "身份变化拒绝路径不得启动 app-server RPC")


def run(ctx):
    prepared = False
    completed = False
    with ctx.case("usage-attribution"):
        ctx.env["TZ"] = "UTC"
        _prepare(ctx)
        prepared = True
        started_day = datetime.now(timezone.utc).date().isoformat()
        with chat(ctx) as peer:
            peer.until("session_queue")
            turn(ctx, peer, "history-fixture", expected="fixture first")
        completed = True
        _role_ledger(ctx, {started_day, datetime.now(timezone.utc).date().isoformat()})

    with ctx.case("history-replay-rotation"):
        if not completed:
            ctx.block("历史清理需要前置用例真正完成一轮聊天")
        _history_cleanup(ctx)

    with ctx.case("global-usage-dedup", covers=("usage-attribution",)):
        ctx.gateway()
        _global_usage_dedup(ctx)

    with ctx.case("history-context-rotation", covers=("history-replay-rotation",)):
        if not prepared:
            ctx.block("上下文轮转需要可用的隔离网关和 Claude 夹具")
        _context_rotation(ctx)

    with ctx.case("history-cross-execution-refresh"):
        if not prepared:
            ctx.block("跨执行历史刷新需要启动隔离网关和 Claude 夹具")
        _shared_history_refresh(ctx)

    terminal = None
    managed_codex = None
    with ctx.case("terminal-turn-ledger"):
        terminal = _terminal_fixture(ctx)
        _terminal_turn_ledger(ctx, terminal)

    with ctx.case("terminal-claude-settings-merge", covers=("terminal-turn-ledger",)):
        if terminal is None:
            ctx.block("等待终端夹具初始化")
        _terminal_claude_settings_merge(ctx, terminal)

    with ctx.case("terminal-codex-trust"):
        if terminal is None:
            ctx.block("等待终端夹具初始化")
        managed_codex = _terminal_codex_trust_suite(ctx, terminal)

    with ctx.case("terminal-codex-executable-binding", covers=("terminal-codex-trust",)):
        if terminal is None or managed_codex is None:
            ctx.block("等待受管 Codex 终端初始化")
        _terminal_codex_executable_binding(ctx, terminal, managed_codex)

    with ctx.case("terminal-codex-trust-without-lease", covers=("terminal-codex-trust",)):
        if terminal is None:
            ctx.block("等待终端夹具初始化")
        _terminal_codex_trust_without_lease(ctx, terminal)

    with ctx.case("terminal-codex-trust-changed-identity", covers=("terminal-codex-trust",)):
        if terminal is None or managed_codex is None:
            ctx.block("等待受管 Codex 终端初始化")
        _terminal_codex_trust_changed_identity(ctx, terminal, managed_codex)

    with ctx.case("terminal-failed-restart", covers=("terminal-turn-ledger", "terminal-codex-trust")):
        if terminal is None:
            terminal = _terminal_fixture(ctx)
        _terminal_failed_restart(ctx, terminal)

    with ctx.case("terminal-tmux-attach-lifecycle", covers=("terminal-turn-ledger",)):
        if terminal is None:
            ctx.block("等待终端用例完成宿主 tmux、隔离工作区和 Rust 路由接线")
        _terminal_tmux_lifecycle(ctx, terminal)
