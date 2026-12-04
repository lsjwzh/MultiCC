"""Exercise the production scheduler through HTTP and turn-scoped Router tools."""

import json
import sys

from wire import json_response, write_json


TOOLS = "/api/internal/router-tools/"
FIXTURE = r'''
import json
import os
from pathlib import Path
import re
import sys
import time
from urllib.error import HTTPError
from urllib.request import Request, ProxyHandler, build_opener

root = Path(os.environ["HOME"])
out = root / "orchestration-provider.jsonl"
operation = root / "orchestration-operation.json"
client = build_opener(ProxyHandler({}))
session = os.environ.get("MULTICC_SESSION_ID")
markers = ("09-hold", "09-admit", "09-outsider", "09-restart-timer",
           "09-fifo-first", "09-fifo-second", "09-shell-replay")

def log(value):
    with out.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(value) + "\n")

def call(name, arguments):
    base = os.environ["MULTICC_BASE_URL"]
    if not base.startswith("http://127.0.0.1:"):
        raise RuntimeError("expected loopback gateway")
    request = Request(base + "/api/internal/router-tools/" + name,
                      data=json.dumps({"arguments": arguments}).encode(),
                      headers={"Content-Type": "application/json",
                               "x-multicc-router-capability": os.environ["MULTICC_ROUTER_CAPABILITY"]})
    try:
        with client.open(request, timeout=8) as response:
            result = {"http": response.status, "body": json.load(response)}
    except HTTPError as failure:
        result = {"http": failure.code, "body": json.load(failure)}
    log({"session": session, "tool": name, "result": result})
    return result

def emit(event):
    print(json.dumps(event), flush=True)

for line in sys.stdin:
    event = json.loads(line)
    control = event.get("request", {})
    if control.get("subtype") in ("initialize", "interrupt"):
        if control["subtype"] == "interrupt":
            log({"phase": "interrupted"})
        emit({"type": "control_response", "response": {"subtype": "success",
              "request_id": event["request_id"]}})
        continue
    if event.get("type") != "user":
        continue
    content = event["message"]["content"]
    prompt = content if isinstance(content, str) else "".join(
        block.get("text", "") for block in content if block.get("type") == "text")
    prompt = next((marker for marker in markers if prompt.strip().endswith(marker)), prompt)
    log({"phase": "launch", "session": session, "prompt": prompt})
    if "09-hold" == prompt.strip():
        emit({"type": "stream_event", "event": {"type": "content_block_delta",
              "index": 0, "delta": {"type": "text_delta", "text": "fixture held"}}})
        continue
    if prompt == "09-fifo-first":
        gate = root / "orchestration-fifo-release"
        deadline = time.monotonic() + 20
        while not gate.is_file() and time.monotonic() < deadline:
            time.sleep(0.02)
        if not gate.is_file():
            emit({"type": "result", "is_error": True, "subtype": "error_during_execution",
                  "errors": ["FIFO fixture was not released"]})
            continue
        log({"phase": "released", "session": session, "prompt": prompt})
    if "09-admit" == prompt.strip():
        args = {"mode": "async", "target_session_id": "worker", "message": "09-dispatched",
                "idempotency_key": "09-admission"}
        admitted = call("dispatch_master", args)
        if admitted["body"].get("ok") is True:
            operation.write_text(json.dumps(admitted["body"]["result"]), encoding="utf-8")
        call("dispatch_master", args)
        call("dispatch_master", dict(args, message="09-conflicting"))
        cancelled = call("dispatch_master",
                         dict(args, message="09-never-dispatch", idempotency_key="09-cancel-dispatch"))
        if cancelled["body"].get("ok") is True:
            call("dispatch_cancel", {"operation_id": cancelled["body"]["result"]["operation_id"]})
    elif "09-outsider" == prompt.strip():
        op = json.loads(operation.read_text(encoding="utf-8"))["operation_id"]
        call("dispatch_status", {"operation_id": op})
        call("dispatch_cancel", {"operation_id": op})
        call("dispatch_slave", {"operation_id": op, "result": "forged receipt", "status": "completed"})
    elif "09-dispatched" in prompt:
        match = re.search(r"\bop_[a-f0-9]{24}\b", prompt)
        if match:
            args = {"operation_id": match.group(0), "result": "09-worker-answer", "status": "completed"}
            call("dispatch_slave", args)
            call("dispatch_slave", args)
    reply = f"reply:{prompt}" if prompt in markers else "09-provider-final"
    emit({"type": "assistant", "message": {"content": [{"type": "text", "text": reply}]}})
    log({"phase": "answer", "session": session, "prompt": prompt})
    emit({"type": "result", "subtype": "success", "is_error": False,
          "result": reply, "usage": {"input_tokens": 13, "output_tokens": 5}})
'''


def trace(ctx):
    path = ctx.home / "orchestration-provider.jsonl"
    if not path.exists():
        return []
    data = path.read_text(encoding="utf-8")
    return [json.loads(line) for line in data.split("\n")[:-1]]


def submit(ctx, shell, prompt):
    return json_response(ctx, "POST", f"/api/task-shells/{shell}/messages",
                         {"clientMsgId": prompt, "text": prompt})


def find_dispatch(ctx, session, ident):
    response = json_response(ctx, "GET", f"/api/sessions/{session}/dispatches?activeOnly=false")
    return next((row for row in response["dispatches"] if row["operationId"] == ident), None)


def terminal(ctx, session, ident, status):
    row = find_dispatch(ctx, session, ident)
    return row if row and row["status"] == status else None


def prepare(ctx):
    if ctx.current_gateway is not None:
        if ctx.port is None or ctx.current_gateway.child.poll() is not None:
            ctx.block("隔离网关启动失败，无法执行第 09 项的真实操作")
        return

    git = ctx.bin / "git"
    if not git.is_file():
        ctx.block("隔离 PATH 缺少 Git，无法生成实际任务工作区")
    ctx.command("orchestration-git-init", [git, "init", "-b", "main"])
    ctx.command("orchestration-git-baseline", [git, "commit", "--allow-empty", "-m", "fixture"])
    write_json(ctx.state / "directories.json", [
        {"id": "fixture-dir", "name": "fixture", "path": str(ctx.work), "baseBranch": "main"}
    ])
    sessions = ("owner", "worker", "outsider", "fifo", "replay", "timer")
    write_json(ctx.state / "sessions.json", [
        {"id": session, "label": session, "dirId": "fixture-dir", "kind": "chat", "cli": "claude",
         "workspaceState": "planned", "branch": f"multicc/{session}",
         "worktreePath": str(ctx.work / ".multicc-worktrees" / session)}
        for session in sessions
    ])
    fixture = ctx.root / "orchestration-claude"
    fixture.write_text(f"#!{sys.executable}\n{FIXTURE}", encoding="utf-8")
    fixture.chmod(0o700)
    ctx.expose("claude", fixture)
    ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(fixture)})


def open_shell(ctx, session):
    opened = json_response(ctx, "POST", "/api/task-shells", {"sessionId": session})
    shell = opened.get("id") or opened.get("shellId") or opened.get("shell", {}).get("id")
    ctx.require(bool(shell), f"canonical task shell for {session}")
    return shell


def provider_steps(ctx, *prompts):
    return [(r["phase"], r["prompt"]) for r in trace(ctx) if r.get("prompt") in prompts]


def message_history(ctx, session):
    history = json_response(ctx, "GET", f"/api/sessions/{session}/history?limit=20")
    return [(row["role"], row["content"]) for row in history["messages"]
            if row.get("role") in ("user", "assistant")]


def queue(ctx, session):
    return json_response(ctx, "GET", f"/api/sessions/{session}/queue")["queue"]


def queue_idle(ctx, session):
    current = queue(ctx, session)
    return current["state"] == "idle" and not current["queued"]


def check_shell_fifo(ctx):
    shell = open_shell(ctx, "fifo")
    first, second = "09-fifo-first", "09-fifo-second"
    gate = ctx.home / "orchestration-fifo-release"
    head = submit(ctx, shell, first)
    try:
        ctx.wait(lambda: ("launch", first) in provider_steps(ctx, first),
                 "first task-shell delivery reached the held provider turn")
        tail = submit(ctx, shell, second)
        ctx.require(head["sessionId"] == tail["sessionId"] and head["taskId"] == tail["taskId"]
                    and head["receiptId"] != tail["receiptId"],
                    "both messages were admitted to the same task and each got its own receipt")
        pending = queue(ctx, head["sessionId"])
        ctx.require(any(row["text"] == second for row in pending["queued"])
                    and provider_steps(ctx, first, second) == [("launch", first)],
                    "second delivery is durably queued while the first is held at the gate")
    finally:
        gate.touch()

    expected = [("user", first), ("assistant", f"reply:{first}"),
                ("user", second), ("assistant", f"reply:{second}")]
    ctx.wait(lambda: queue_idle(ctx, head["sessionId"]),
             "both task-shell deliveries completed and drained the FIFO", timeout=20, interval=0.2)
    ctx.require(message_history(ctx, head["sessionId"]) == expected and provider_steps(ctx, first, second) == [
        ("launch", first), ("released", first), ("answer", first),
        ("launch", second), ("answer", second),
    ], "opening the gate produced exactly one answer per delivery, in FIFO order")
    ctx.event("orchestration-fifo-proof", path="home/orchestration-provider.jsonl",
              receipts=[head["receiptId"], tail["receiptId"]], evidence=True)


def router_calls(ctx, session, *names):
    return [r["result"] for r in trace(ctx) if r.get("session") == session and r.get("tool") in names]


def check_dispatch(ctx):
    forged = ctx.http("POST", TOOLS + "dispatch_status", {"arguments": {}},
                      headers={"x-multicc-router-capability": "a" * 43})
    ctx.require(forged.status in (401, 403), "global auth and a forged header fail Router scope")

    submit(ctx, open_shell(ctx, "worker"), "09-hold")
    ctx.wait(lambda: ("launch", "09-hold") in provider_steps(ctx, "09-hold"),
             "worker fixture has a live provider turn")
    submit(ctx, open_shell(ctx, "owner"), "09-admit")
    ctx.wait(lambda: len(router_calls(ctx, "owner", "dispatch_master")) == 4
             and len(router_calls(ctx, "owner", "dispatch_cancel")) == 1,
             "provider made scoped admission and cancellation calls")
    first, duplicate, conflict, cancelled = router_calls(ctx, "owner", "dispatch_master")
    ctx.require(first["http"] == duplicate["http"] == cancelled["http"] == 200
                and conflict["http"] == 409,
                "real Router owner accepts the same request and rejects changed content")
    admitted = first["body"]["result"]
    op = admitted["operation_id"]
    ctx.require(duplicate["body"]["result"]["duplicate"] is True
                and duplicate["body"]["result"]["operation_id"] == op and admitted["queued"],
                "same idempotency key and canonical spec retain one queued operation")
    cancel_id = cancelled["body"]["result"]["operation_id"]
    removed = find_dispatch(ctx, "owner", cancel_id)
    ctx.require(removed and removed["status"] == "cancelled" and removed["startedAt"] is None,
                "dispatch owner removed its other queued operation without launching it")
    queued = find_dispatch(ctx, "owner", op)
    ctx.require(queued and queued["status"] == "admitted" and queued["queueState"] == "queued"
                and queued["executionSessionId"] == "worker",
                "durable operation projects the real target FIFO before dequeue")

    submit(ctx, open_shell(ctx, "outsider"), "09-outsider")
    outsider_tools = ("dispatch_status", "dispatch_cancel", "dispatch_slave")
    rejected = ctx.wait(
        lambda: results if len(results := router_calls(ctx, "outsider", *outsider_tools)) == 3 else None,
        "unrelated tool caller attempted read, cancel and receipt",
    )
    ctx.require([result["http"] for result in rejected] == [404, 404, 403]
                and find_dispatch(ctx, "owner", op)["status"] == "admitted",
                "unrelated valid turn cannot read, cancel or settle the operation")
    json_response(ctx, "POST", "/api/sessions/worker/queue/action",
                  {"action": "cancel", "confirm": True})
    completed = ctx.wait(lambda: terminal(ctx, "owner", op, "completed"),
                         "released scheduler dequeues and settles the dispatch", timeout=20)
    ctx.require(completed["terminal"] and completed["startedAt"] and completed["completedAt"],
                "admitted operation actually started and reached a stored terminal state")
    worker_receipts = ctx.wait(
        lambda: results if len(results := router_calls(ctx, "worker", "dispatch_slave")) == 2 else None,
        "worker and duplicate receipt both reached the scheduler",
    )
    ctx.require(all(r["http"] == 200 for r in worker_receipts)
                and [r["body"]["result"]["duplicate"] for r in worker_receipts] == [False, True],
                "receipt commits once and retries read terminal state")
    ctx.wait(lambda: any(r.get("phase") == "answer" and "09-worker-answer" in r.get("prompt", "")
                         for r in trace(ctx) if r.get("session") == "owner"),
             "durable result outbox woke the dispatch owner", timeout=15)
    ctx.event("orchestration-dispatch-proof", path="home/orchestration-provider.jsonl",
              operation=op, evidence=True)
    return op, completed["completedAt"]


def check_restart(ctx):
    replay_shell = open_shell(ctx, "replay")
    prompt = "09-shell-replay"
    receipt = submit(ctx, replay_shell, prompt)
    history = [("user", prompt), ("assistant", f"reply:{prompt}")]
    ctx.wait(lambda: history[-1] in message_history(ctx, receipt["sessionId"]),
             "task-shell receipt has a durable answer before restart", timeout=15, interval=0.2)
    ctx.wait(lambda: queue_idle(ctx, receipt["sessionId"]),
             "task-shell sender completed its turn before restart", timeout=10, interval=0.2)

    timer_prompt, cancelled_prompt = "09-restart-timer", "09-never-execute"
    schedules = "/api/sessions/timer/scheduled-messages"
    data = {"message": timer_prompt, "delaySeconds": 12, "clientScheduleId": "09-timer"}
    timer = json_response(ctx, "POST", schedules, data, status=201)["scheduledMessage"]
    duplicate = json_response(ctx, "POST", schedules, data)
    ctx.require(duplicate["duplicate"] and duplicate["scheduledMessage"]["id"] == timer["id"],
                "composer timer retries preserve a persisted identity")
    json_response(ctx, "POST", schedules, dict(data, message="conflict"), status=409)
    json_response(ctx, "DELETE", f"/api/sessions/outsider/scheduled-messages/{timer['id']}", status=404)
    cancel_data = dict(data, message=cancelled_prompt, delaySeconds=4, clientScheduleId="09-cancel")
    cancelled = json_response(ctx, "POST", schedules, cancel_data, status=201)["scheduledMessage"]
    ctx.require(json_response(ctx, "DELETE", f"{schedules}/{cancelled['id']}")["ok"],
                "pending timer can be cancelled only in its addressed session")
    listing = json_response(ctx, "GET", schedules)["scheduledMessages"]
    ctx.require([row["id"] for row in listing] == [timer["id"]] and not provider_steps(ctx, timer_prompt),
                "uncancelled timer remains pending ahead of restart")

    ctx.restart()
    replay = submit(ctx, replay_shell, prompt)
    ctx.require(all(receipt[key] == replay[key] for key in ("receiptId", "taskId", "sessionId")),
                "same task-shell input returns its original receipt and execution after restart")
    conflict = json_response(ctx, "POST", f"/api/task-shells/{replay_shell}/messages",
                             {"clientMsgId": prompt, "text": "09-changed"}, status=409)
    ctx.require(conflict.get("code") == "idempotency_conflict",
                "changed task-shell input with the original clientMsgId returns 409")

    ctx.wait(lambda: ("answer", timer_prompt) in provider_steps(ctx, timer_prompt),
             "due timer wakes the real worker after restart without a connected client", timeout=25)
    ctx.wait(lambda: ("assistant", f"reply:{timer_prompt}") in message_history(ctx, "timer"),
             "the scheduled provider answer is durable", timeout=10, interval=0.2)
    ctx.wait(lambda: queue_idle(ctx, receipt["sessionId"]),
             "task-shell replay left the execution FIFO empty", timeout=10, interval=0.2)
    listing = json_response(ctx, "GET", schedules)["scheduledMessages"]
    ctx.require(all(row["id"] != timer["id"] for row in listing)
                and provider_steps(ctx, timer_prompt, cancelled_prompt) == [
                    ("launch", timer_prompt), ("answer", timer_prompt)
                ], "the pending timer executes once and the cancelled timer never launches")
    ctx.require(message_history(ctx, receipt["sessionId"]) == history
                and provider_steps(ctx, prompt, "09-changed") == [("launch", prompt), ("answer", prompt)],
                "task-shell history and provider input each show one delivery across restart")
    ctx.event("orchestration-recovery-proof", path="home/orchestration-provider.jsonl",
              timer=timer["id"], receipt=receipt["receiptId"], evidence=True)


def run(ctx):
    dispatch = None
    with ctx.case("operation-queue-complete"):
        prepare(ctx)
        check_shell_fifo(ctx)
        dispatch = check_dispatch(ctx)

    with ctx.case("operation-receipt-restart"):
        prepare(ctx)
        check_restart(ctx)
        if dispatch is None:
            ctx.block("任务壳收据和定时器恢复已验证，派工回执恢复需要首个用例先取得终态回执")
        op, completed_at = dispatch
        durable = find_dispatch(ctx, "owner", op)
        ctx.require(durable and durable["status"] == "completed" and durable["completedAt"] == completed_at,
                    "restart preserves the original terminal dispatch receipt")
        runs = [r["prompt"] for r in trace(ctx) if r.get("phase") == "launch"]
        ctx.require(sum("09-dispatched" in prompt for prompt in runs) == 1
                    and all("09-never-dispatch" not in prompt for prompt in runs),
                    "restart neither replays the settled dispatch nor launches the cancelled dispatch")
