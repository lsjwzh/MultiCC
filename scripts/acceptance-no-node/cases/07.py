"""Exercise admission and writer ownership through the standalone chat socket."""

from contextlib import closing
import json
import os
from pathlib import Path
import signal
import sqlite3
import sys
from urllib.parse import quote

from chat_scenarios import prepare, turn
from harness import processes, sha256
from wire import chat, json_response

CANCEL_SESSION = "07-cancel"
RECOVERY_SESSION = "07-recovery"
HANDOFF_SESSION = "07-handoff"
DEFERRED_SESSION = "07-deferred-handoff"
MARKER = "07-claude-marker.tsv"
SUCCESS = "07 fixture success"
TURN_FRAMES = {"chat_msg_meta", "error", "stream_start", "stream_event", "provider_route_event",
               "assistant", "result", "stream_end"}


def _markers(ctx):
    path = ctx.home / MARKER
    if not path.is_file():
        return []
    rows = path.read_text(encoding="utf-8").split("\n")[:-1]
    return [(kind, int(pid), int(pgid), tag) for kind, pid, pgid, tag in (row.split("\t") for row in rows)]


def _writer(ctx, tag):
    matches = [(pid, pgid) for kind, pid, pgid, value in _markers(ctx) if kind == "user" and value == tag]
    ctx.require(len(matches) == 1, f"外部 Claude 恰好收到一次 {tag}")
    pid, pgid = matches[0]
    ctx.require(pid > 1 and pid == pgid and pgid != os.getpgrp(), "Claude 在隔离的独立进程组中执行")
    ctx.event("claude-writer-marker", evidence=True, path=f"home/{MARKER}", tag=tag, pid=pid, pgid=pgid)
    return pid, pgid


def _group_gone(pgid):
    try:
        os.killpg(pgid, 0)
    except ProcessLookupError:
        return True
    except PermissionError:
        # macOS can briefly report EPERM while the kernel is reaping the group.
        return False
    return False


def _writer_exited(ctx, writer, *, code, interrupted=False):
    pid, pgid = writer
    ctx.wait(lambda: _group_gone(pgid), "Claude 进程组探测返回 ESRCH", timeout=10)
    events = [(kind, tag) for kind, proc, group, tag in _markers(ctx) if (proc, group) == writer]
    ctx.require(("exit", str(code)) in events, "外部 Claude 记录预期退出码")
    if interrupted:
        ctx.require(events.count(("interrupt", "")) == 1, "隔离 Claude 恰好收到一次 interrupt")
    ctx.event("claude-writer-exit", evidence=True, pid=pid, pgid=pgid, probe="ESRCH", lifecycle=events)


def _message(tag, key):
    return {"type": "user_message", "text": tag, "clientMsgId": key}


def _begin(ctx, peer, tag, key):
    peer.send(_message(tag, key))
    return _admission(ctx, peer, tag, key)


def _admission(ctx, peer, tag, key):
    meta = peer.until("chat_msg_meta")
    start = peer.until("stream_start")
    route = peer.until("provider_route_event")
    ctx.require(meta.get("clientMsgId") == key and meta["message"].get("content") == tag
                and bool(meta.get("id")) and start["turnId"] == meta["message"]["turnId"] == route["turnId"]
                and route.get("routePhase") == "selected" and bool(route.get("routeAttemptId")),
                "准入回执、流开始和路由选中指向同一个原始回合")
    return meta, route


def _same_attempt(frame, route):
    return frame.get("turnId") == route["turnId"] and frame.get("routeAttemptId") == route["routeAttemptId"]


def _reply_frames(ctx, peer, message):
    peer.send(message)
    peer.send({"type": "ping"})
    frames = []
    for _ in range(96):
        frame = peer.receive()
        if frame.get("type") == "pong":
            return frames
        ctx.require(frame.get("type") != "__closed__", "网关保持连接直到回应 pong")
        if frame.get("type") in TURN_FRAMES:
            frames.append(frame)
    raise AssertionError("网关未返回用于截止读取的 pong")


def _only_ack(ctx, frames, meta):
    ctx.require(len(frames) == 1 and frames[0].get("type") == "chat_msg_meta"
                and frames[0]["message"] == meta["message"] and frames[0]["id"] == meta["id"]
                and frames[0].get("clientMsgId") == meta["clientMsgId"],
                "同 clientMsgId 同文只返回原消息 ID、turnId 和 clientMsgId 的回执")


def _only_error(ctx, frames, code):
    ctx.require([(frame.get("type"), frame.get("code")) for frame in frames] == [("error", code)],
                f"网关仅返回 {code}，未启动其他回合")


def _successful_turn(ctx, peer, tag):
    _, route = turn(ctx, peer, tag, expected=SUCCESS)
    _writer_exited(ctx, _writer(ctx, tag), code=0)
    return route


def _failed_turn(ctx, peer, tag, recovery_tag, exit_code):
    _, route = _begin(ctx, peer, tag, tag)
    failure = peer.until("error")
    failed = peer.until("provider_route_event")
    ctx.require(failure.get("code") == "chat_provider_error" and _same_attempt(failure, route)
                and failed.get("routePhase") == "failed" and _same_attempt(failed, route),
                "Claude 失败及终止帧归属于同一次路由尝试")
    peer.until("stream_end")
    _writer_exited(ctx, _writer(ctx, tag), code=exit_code)
    _successful_turn(ctx, peer, recovery_tag)


def _exit_before_result(ctx):
    with chat(ctx) as peer:
        peer.until("session_queue")
        _failed_turn(ctx, peer, "exit-before-result", "after-exit", 42)


def _held_frame(ctx, peer, route, tag):
    event = {"type": "content_block_delta", "index": 0,
             "delta": {"type": "thinking_delta", "thinking": f"replay-{tag}"}}
    frame = peer.until("stream_event", predicate=lambda row: row.get("event") == event)
    ctx.require(_same_attempt(frame, route), "真实 Claude 的 thinking_delta 标记归属同一回合和尝试")
    return frame


def _cancel_held(ctx):
    with chat(ctx, CANCEL_SESSION) as peer:
        peer.until("session_queue")
        meta, route = _begin(ctx, peer, "hold", "h")
        hold = _held_frame(ctx, peer, route, "hold")
        writer = _writer(ctx, "hold")
        ctx.require(not _group_gone(writer[1]), "关闭首个连接时 hold 进程组仍活跃")

    with chat(ctx, CANCEL_SESSION) as replay:
        system = replay.until("system")
        ctx.require(system.get("is_streaming") is True and system.get("turnId") == route["turnId"]
                    and _same_attempt(system.get("providerRoute") or {}, route),
                    "重连报告同一个仍在运行的回合和尝试")
        history = replay.until("chat_history")["messages"]
        ctx.require(len(history) == 1 and history[0].get("role") == "user" and history[0].get("id") == meta["id"]
                    and history[0].get("clientMsgId") == "h" and history[0].get("turnId") == route["turnId"],
                    "重连历史仅有持久用户消息，thinking_delta 留在原始帧回放中")
        replayed = _held_frame(ctx, replay, route, "hold")
        ctx.require(replayed == hold, "重连重放原 stream_event")
        replay.until("session_queue")
        _only_ack(ctx, _reply_frames(ctx, replay, _message("hold", "h")), meta)
        conflicting = _reply_frames(ctx, replay, _message("conflicting-hold", "h"))
        busy = _reply_frames(ctx, replay, _message("busy-hold", "other-key"))

        replay.send({"type": "cancel"})
        released = replay.until("provider_route_event")
        ctx.require(released.get("routePhase") == "released" and _same_attempt(released, route),
                    "取消释放原 hold 尝试")
        replay.until("stream_end")
        _writer_exited(ctx, writer, code=0, interrupted=True)
        next_route = _successful_turn(ctx, replay, "after-cancel")
        ctx.require(next_route["turnId"] != route["turnId"] and next_route["routeAttemptId"] != route["routeAttemptId"],
                    "旧进程退出后新 key 完成，取得新的回合和路由尝试")
        _only_ack(ctx, _reply_frames(ctx, replay, _message("hold", "h")), meta)

    _only_error(ctx, busy, "session_busy")
    _writer(ctx, "hold")
    ctx.require(not any(kind == "user" and tag in ("conflicting-hold", "busy-hold")
                        for kind, _, _, tag in _markers(ctx)), "同 key 异参和新 key 忙拒绝均未交给 Claude")
    _only_error(ctx, conflicting, "idempotency_conflict")


def _assert_recovered_row(ctx, history, meta):
    old_rows = [row for row in history if row.get("role") == "user" and row.get("clientMsgId") == "recover-key"]
    ctx.require(len(old_rows) == 1 and old_rows[0]["id"] == meta["id"]
                and old_rows[0].get("turnId") == meta["message"]["turnId"]
                and old_rows[0]["content"] == "recover-hold", "旧 clientMsgId 仅有一条原始用户消息")


def _durable_turn(ctx, session):
    path = ctx.state / "orchestration.sqlite"
    if not path.is_file():
        return None
    with closing(sqlite3.connect(str(path), timeout=1)) as db:
        db.execute("PRAGMA query_only = ON")
        try:
            row = db.execute("SELECT active_turn_json, category_json FROM orchestration_session_work_state "
                             "WHERE session_id = ?", (session,)).fetchone()
        except sqlite3.OperationalError as error:
            if str(error) == "no such table: orchestration_session_work_state":
                return None
            raise
    if row is None:
        return None
    active, category = (json.loads(value) or {} for value in row)
    return active.get("_activeTurn"), category.get("nativeWriter")


def _recover_held(ctx):
    with chat(ctx, RECOVERY_SESSION) as peer:
        peer.until("session_queue")
        meta, route = _begin(ctx, peer, "recover-hold", "recover-key")
        _held_frame(ctx, peer, route, "recover-hold")
    pid, pgid = _writer(ctx, "recover-hold")
    old = ctx.current_gateway

    def waiting_writer():
        row = processes().get(pid)
        if row and row["parent"] == old.child.pid and row["group"] == pgid and row["args"] == "/bin/sleep 120":
            return row
        return None

    writer = ctx.wait(waiting_writer, "真实 Claude 子进程在原组内进入独立等待")
    old.known.add(pid)
    old.observed[pid] = writer
    try:
        guard = ctx.state / "chat-writers" / f"{route['turnId']}.lock"
        durable = _durable_turn(ctx, RECOVERY_SESSION)
        if not guard.is_file() or durable is None:
            ctx.block("当前候选缺少强杀恢复需要的持久锁或会话 SQLite 路由状态")
        active, lease = durable
        expected = {"turnId": route["turnId"], "attemptId": route["routeAttemptId"], "transport": "local", "pid": pid}
        ctx.require(isinstance(active, dict) and active.get("turnId") == route["turnId"] and isinstance(lease, dict)
                    and all(lease.get(key) == value for key, value in expected.items()),
                    "SIGKILL 前 SQLite 的本地 writer 与真实 Claude PID、回合和尝试一致")
        ctx.event("claude-writer-durable-before-kill", evidence=True, session=RECOVERY_SESSION,
                  turnId=lease["turnId"], attemptId=lease["attemptId"], transport=lease["transport"], pid=pid, pgid=pgid)
        old.child.kill()
        ctx.require(old.child.wait(timeout=10) == -signal.SIGKILL, "仅 SIGKILL 隔离网关本身")
        old.stop(require_clean=False, detached_group=pgid)
        orphan = processes().get(pid, {})
        ctx.require(not _group_gone(pgid) and orphan.get("group") == pgid
                    and orphan.get("args") == writer["args"], "旧网关退出后真实 Claude 进程仍在原组内等待")
        ctx.require(_durable_turn(ctx, RECOVERY_SESSION) == durable,
                    "新网关启动前，原会话的已提交 writer 状态仍在 SQLite")
        ctx.event("claude-writer-survived-gateway-kill", evidence=True, gatewayPid=old.child.pid,
                  pid=pid, pgid=pgid, turnId=route["turnId"], gatewayExitCode=old.child.returncode)
        ctx.current_gateway = None
        ctx.port = None
        ctx.gateway()
        ctx.wait(lambda: _group_gone(pgid), "新网关主动回收旧 Claude 进程组", timeout=10)
        ctx.wait(lambda: _durable_turn(ctx, RECOVERY_SESSION) == (None, None),
                 "新网关清除 SQLite 中的旧 nativeWriter 与活动回合", timeout=10)
        ctx.event("claude-writer-recovered", evidence=True, pid=pid, pgid=pgid, probe="ESRCH",
                  session=RECOVERY_SESSION, nativeWriter=None, activeTurn=None)
        with chat(ctx, RECOVERY_SESSION) as peer:
            system = peer.until("system")
            history = peer.until("chat_history")["messages"]
            queue = peer.until("session_queue")
            ctx.require(system.get("is_streaming") is False and queue.get("state") == "idle",
                        "崩溃恢复后的会话和队列均空闲")
            _assert_recovered_row(ctx, history, meta)
            _only_ack(ctx, _reply_frames(ctx, peer, _message("recover-hold", "recover-key")), meta)
            next_route = _successful_turn(ctx, peer, "after-restart")
            ctx.require(next_route["turnId"] != route["turnId"] and next_route["routeAttemptId"] != route["routeAttemptId"],
                        "恢复后新 key 使用新回合和尝试正常完成")
            _writer(ctx, "recover-hold")
        with chat(ctx, RECOVERY_SESSION) as peer:
            _assert_recovered_row(ctx, peer.until("chat_history")["messages"], meta)
    finally:
        remaining = processes().get(pid)
        if remaining and remaining["group"] == pgid and remaining["args"] == writer["args"]:
            ctx.event("claude-writer-cleanup", pid=pid, pgid=pgid)
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            ctx.wait(lambda: _group_gone(pgid), "回收测试未通过时清理隔离 Claude 进程组", timeout=5)


def _stage_codex_observer(ctx):
    source = ctx.here / "fixtures" / "06-cli.py"
    if not source.is_file():
        return None
    directory = ctx.root / "07-codex"
    directory.mkdir()
    (directory / "codex").write_bytes(source.read_bytes())
    executable = directory / "observe-codex"
    observer = ctx.here / "fixtures" / "07-codex-observer.py"
    executable.write_bytes(f"#!{sys.executable}\n".encode() + observer.read_bytes())
    executable.chmod(0o700)
    ctx.env["MULTICC_CODEX_BIN"] = str(executable)
    ctx.event("handoff-codex-fixture", path="fixtures/06-cli.py", sha256=sha256(source))
    return directory / "turn-prompts.jsonl"


def _session_path(session):
    return f"/api/sessions/{quote(session, safe='')}"


def _history(ctx, session):
    return json_response(ctx, "GET", _session_path(session) + "/history?limit=12")["messages"]


def _switch(ctx, session):
    return json_response(ctx, "POST", _session_path(session) + "/switch-cli",
                         {"cli": "codex-exp", "fresh": True})


def _finish_success(ctx, peer, route, text):
    assistant = peer.until("assistant")
    blocks = assistant["message"]["content"]
    completed = peer.until("provider_route_event")
    ctx.require(_same_attempt(assistant, route) and _same_attempt(completed, route)
                and any(block.get("text") == text for block in blocks)
                and completed.get("routePhase") == "succeeded", "原尝试产生预期回复并成功结束")
    peer.until("stream_end")


def _observed_prompt(ctx, trace, session, previous_count, tag, checkpoint):
    rows = [json.loads(line) for line in trace.read_text(encoding="utf-8").splitlines()] if trace.is_file() else []
    added = rows[previous_count:]
    ctx.require(len(added) == 1 and Path(added[0]["cwd"]).resolve() == (ctx.work / session).resolve()
                and len(added[0]["prompts"]) == 1, "外部 Codex 只在原会话工作目录收到一次 turn/start")
    prompt = added[0]["prompts"][0]
    ctx.require(prompt.rstrip().endswith(tag), "Codex RPC 收到本次用户请求")
    prefix = "[MultiCC CLI handoff v1]"
    if checkpoint is not None:
        ctx.require(prompt.count(prefix) == 1 and f"Handoff id: {checkpoint}\n" in prompt
                    and "switched from claude to codex-exp" in prompt and SUCCESS in prompt,
                    "外部 Codex 实际收到一次带原 Claude 内容和 handoffId 的 checkpoint")
    else:
        ctx.require(prefix not in prompt and "Handoff id:" not in prompt, "后一回合的 RPC 未重复注入 handoff")
    ctx.event("handoff-codex-prompt", evidence=True, session=session, path=str(trace.relative_to(ctx.root)),
              row=previous_count + 1, pid=added[0]["pid"], checkpointId=checkpoint)
    return len(rows)


def _verify_handoff(ctx, session, trace, original, *, checkpoint=None):
    before = len(trace.read_text(encoding="utf-8").splitlines()) if trace.is_file() else 0
    first, second = "relay-06-normal", "relay-06-router"
    with chat(ctx, session) as peer:
        peer.until("session_queue")
        if checkpoint is None:
            peer.send(_message(first, "handoff-first"))
            switched = peer.until("cli_switched")
            checkpoint = switched.get("handoffId")
            ctx.require(switched.get("fromCli") == "claude" and switched.get("cli") == "codex-exp"
                        and isinstance(checkpoint, str) and bool(checkpoint), "新回合应用已延后的 Claude 到 Codex 切换")
            _, route = _admission(ctx, peer, first, "handoff-first")
        else:
            _, route = _begin(ctx, peer, first, "handoff-first")
        ctx.require(route.get("cli") == "codex-exp", "同一会话的新尝试由 Codex app-server 接管")
        _finish_success(ctx, peer, route, first + " reply")
        count = _observed_prompt(ctx, trace, session, before, first, checkpoint)
        history = _history(ctx, session)
        rows = {row["id"]: (row["role"], row["content"]) for row in history}
        ctx.require(bool(original) and all(rows.get(row["id"]) == (row["role"], row["content"]) for row in original),
                    "切换后同一会话仍保留原 Claude 历史和消息 ID")
        assistants = [row for row in history if row.get("role") == "assistant" and row.get("turnId") == route["turnId"]]
        ctx.require(len(assistants) == 1 and assistants[0].get("contextCheckpointId") == checkpoint,
                    "首个 Codex 尝试的持久助手消息标明已使用的 handoffId")

        _, following = _begin(ctx, peer, second, "handoff-next")
        ctx.require(following.get("cli") == "codex-exp" and following["turnId"] != route["turnId"],
                    "下一次使用同一 Codex 路由启动新的回合")
        _finish_success(ctx, peer, following, second + " reply")
        _observed_prompt(ctx, trace, session, count, second, None)
        history = _history(ctx, session)
        consumed = [row["id"] for row in history if row.get("contextCheckpointId") == checkpoint]
        ctx.require(consumed == [assistants[0]["id"]], "持久历史中只有首个 Codex 回复消费该 checkpoint")


def _switch_idle(ctx, trace):
    session = HANDOFF_SESSION
    with chat(ctx, session) as peer:
        peer.until("session_queue")
        initial = _successful_turn(ctx, peer, "handoff-claude-first")
        ctx.require(initial.get("cli") == "claude", "普通会话由外部 Claude 正常完成原回合")
    original = _history(ctx, session)
    switched = _switch(ctx, session)
    checkpoint = switched.get("handoffId")
    ctx.require(switched.get("changed") is True and switched.get("cli") == "codex-exp"
                and isinstance(checkpoint, str) and bool(checkpoint), "空闲会话返回已切换及非空 handoffId")
    _verify_handoff(ctx, session, trace, original, checkpoint=checkpoint)


def _switch_after_hold(ctx, trace):
    session = DEFERRED_SESSION
    tag = "handoff-claude-hold"
    release = ctx.home / "07-release-handoff"
    with chat(ctx, session) as peer:
        try:
            peer.until("session_queue")
            _, route = _begin(ctx, peer, tag, "defer-handoff")
            _held_frame(ctx, peer, route, tag)
            writer = _writer(ctx, tag)
            staged = _switch(ctx, session)
            ctx.require(staged.get("changed") is False and staged.get("deferred") is True
                        and staged.get("appliesOn") == "next_turn" and staged.get("cli") == "claude"
                        and staged.get("pendingConfiguration", {}).get("cli") == "codex-exp",
                        "长回合中提交的切换只在下一回合生效")
            with chat(ctx, session) as live:
                system = live.until("system")
                ctx.require(system.get("cli") == "claude" and system.get("is_streaming") is True
                            and _same_attempt(system.get("providerRoute") or {}, route) and not _group_gone(writer[1]),
                            "原 Claude 尝试仍然运行，CLI 未提前切换")
        finally:
            release.touch()
        _finish_success(ctx, peer, route, SUCCESS)
        _writer_exited(ctx, writer, code=0)
    _verify_handoff(ctx, session, trace, _history(ctx, session))


def run(ctx):
    ready = False
    codex_trace = None
    with ctx.case("turn-admission-retry"):
        codex_trace = _stage_codex_observer(ctx)
        handoff_sessions = []
        if codex_trace is not None:
            for session in (HANDOFF_SESSION, DEFERRED_SESSION):
                workspace = ctx.work / session
                workspace.mkdir()
                handoff_sessions.append({"id": session, "kind": "chat", "cli": "claude",
                                         "worktreePath": str(workspace), "workspaceState": "awake", "autoCommit": False})
        ctx.env["CLAUDE_CODE_MULTICC_07_PYTHON"] = sys.executable
        prepare(ctx, sessions=("native", CANCEL_SESSION, RECOVERY_SESSION), fixture="07-claude",
                extra_sessions=handoff_sessions)
        ready = True
        with chat(ctx) as peer:
            peer.until("session_queue")
            _failed_turn(ctx, peer, "fail", "after-result-error", 0)

    exercises = (
        ("claude-exit-before-result", "turn-admission-retry", _exit_before_result),
        ("turn-cancel-hold", "turn-cancel-hold", _cancel_held),
        ("claude-writer-crash-recovery", "turn-cancel-hold", _recover_held),
    )
    for name, covers, exercise in exercises:
        with ctx.case(name, covers=(covers,)):
            if not ready:
                ctx.block("需要就绪的无 Node 网关和隔离 Claude 可执行程序")
            exercise(ctx)

    for name, covers, exercise in (
        ("cli-switch-checkpoint", "turn-admission-retry", _switch_idle),
        ("cli-switch-after-held-turn", "turn-cancel-hold", _switch_after_hold),
    ):
        with ctx.case(name, covers=(covers,)):
            if not ready or codex_trace is None:
                ctx.block("等待候选接入 06 外部 Codex app-server 夹具及 07 原生 switch-cli 路由")
            exercise(ctx, codex_trace)

    with ctx.case("relay-writer-stop-proof", covers=("turn-cancel-hold",)):
        ctx.block("借道取消需在正式回合路线验证 result 或 1000 close 后仍占用，直到收到可核对的 writerStopped 退出证据")
