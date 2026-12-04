"""Exercise question delivery and the durable background FIFO without Node."""

from contextlib import closing
from hashlib import sha256
import json
import secrets
import shlex
import shutil
import sqlite3
import sys
import threading
from time import time
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qs, quote, urlencode, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from harness import HOST_ERRORS, RESPONSE_LIMIT
from wire import chat, json_response, mock_json, write_json


OWNER = "native"
OUTSIDER = "outsider"
DIRECT = "direct"
QUESTION = "user-question-answer"
BACKGROUND = "external-detached-restart"
WAIT = f"/api/sessions/{OWNER}/wait"
WAITS = WAIT + "s"
DETACHED = f"/api/sessions/{OWNER}/run-detached"
CALLBACK_ROUTE = "/api/wait/:id/resolve"


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None


OPENER = build_opener(ProxyHandler({}), _NoRedirect())


def _private_json(ctx, method, route, body=None, *, target=None, status=200, headers=None, auth=True):
    fields = {"Accept": "application/json"}
    if auth:
        fields["X-Access-Token"] = ctx.token
    fields.update(headers or {})
    if body is not None:
        fields["Content-Type"] = "application/json"
    request = Request(f"http://127.0.0.1:{ctx.port}{target or route}",
                      data=None if body is None else json.dumps(body).encode(),
                      headers=fields, method=method)
    try:
        try:
            response = OPENER.open(request, timeout=10)
        except HTTPError as error:
            response = error
        with response:
            received = response.code
            raw = response.read(RESPONSE_LIMIT + 1)
    except (URLError, OSError, ValueError) as error:
        raise AssertionError(f"{method} {route} transport failed ({type(error).__name__})") from None
    ctx.event("delivery-http-status", evidence=True, method=method, route=route, status=received)
    ctx.require(len(raw) <= RESPONSE_LIMIT, f"{route} response is bounded")
    try:
        parsed = json.loads(raw)
    except (ValueError, UnicodeError):
        raise AssertionError(f"{route} returned an invalid JSON response") from None
    code = parsed.get("code") if isinstance(parsed, dict) else None
    if received == 503 and isinstance(code, str) and code in HOST_ERRORS:
        ctx.block(f"{route} requires the no-Node delivery owner")
    ctx.require(received == status, f"{method} {route} returned {received}, expected {status}")
    return parsed


def _seed(ctx):
    path = ctx.state / "orchestration.json"
    token = "expired-" + secrets.token_hex(16)
    stamp = int(time() * 1000)
    ident = "wait_acceptance_10_expired"
    write_json(path, {"schemaVersion": 3, "revision": 0, "updatedAt": stamp, "nextOutboxSequence": 1,
                      "outbox": {}, "operations": {}, "tasks": {}, "sessionSchedules": {},
                      "waits": {ident: {"id": ident, "sessionId": OWNER, "mode": "callback",
                                       "status": "pending", "injectPrefix": "", "createdAt": stamp - 10000,
                                       "updatedAt": stamp - 10000, "metadata": {"expireAt": stamp - 5000},
                                       "callbackTokenHash": sha256(token.encode()).hexdigest()}}})
    if not (ctx.bin / "git").is_file():
        ctx.block("the planned task and FIFO delivery fixture requires isolated Git")
    ctx.command("10-git-init", ["git", "init", "-b", "main"])
    ctx.command("10-git-baseline", ["git", "commit", "--allow-empty", "-m", "fixture"])
    write_json(ctx.state / "directories.json", [
        {"id": "10-directory", "name": "delivery fixture", "path": str(ctx.work), "baseBranch": "main"},
    ])
    sessions = [
        {"id": ident, "label": ident, "dirId": "10-directory", "kind": "chat", "cli": "claude",
         "workspaceState": "planned", "branch": f"multicc/{ident}",
         "worktreePath": str(ctx.work / ".multicc-worktrees" / ident)}
        for ident in (OWNER, OUTSIDER)
    ]
    sessions.append({"id": DIRECT, "cwd": str(ctx.work), "kind": "chat", "type": "gateway", "cli": "claude"})
    write_json(ctx.state / "sessions.json", sessions)
    executable = ctx.root / "delivery-claude"
    fixture = ctx.here / "fixtures" / "10-cli.py"
    executable.write_text(f"#!{sys.executable}\n" + fixture.read_text(encoding="utf-8"), encoding="utf-8")
    executable.chmod(0o700)
    ctx.expose("claude", executable)
    ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(executable)})
    return ident, token


def _trace(ctx):
    path = ctx.home / "delivery-provider.jsonl"
    if not path.is_file():
        return []
    # Ignore a concurrent append that has not yet written its newline.
    return [json.loads(line) for line in path.read_text(encoding="utf-8").split("\n")[:-1]]


def _inputs(ctx, session, marker):
    return [row for row in _trace(ctx) if row["kind"] == "provider-input"
            and row["session"] == session and marker in row["markers"]]


def _wait_input(ctx, session, marker):
    def received():
        rows = [row for row in _trace(ctx) if row["kind"] == "provider-input" and marker in row["markers"]]
        if any(not row["session"] or not row["turn"] for row in rows):
            ctx.block("the Claude process has no native turn scope for this delivery")
        ctx.require(all(row["session"] == session for row in rows), "the delivery stays in its addressed session")
        return rows

    rows = ctx.wait(received, f"the {marker} payload reaches the actual provider", timeout=12, interval=0.2)
    ctx.require(len(rows) == 1 and bool(rows[0]["turn"]), "exactly one provider turn received this delivery")
    return rows[0]


def _question_frame(ctx, peer, session):
    for _ in range(96):
        frame = peer.receive()
        if frame.get("type") == "user_input_required":
            return frame
        if frame.get("type") in ("error", "stream_end", "__closed__"):
            if any(row["kind"] == "router-unavailable" and row["session"] in (session, None)
                   for row in _trace(ctx)):
                ctx.block("the Claude turn has no native Router capability or question bridge")
            raise AssertionError(f"{session} ended before delivering its user question")
    raise AssertionError(f"{session} did not send user_input_required")


def _check_direct_question(ctx):
    with chat(ctx, DIRECT) as opened:
        opened.until("session_queue")
        opened.send({"type": "user_message", "text": "10-direct-question", "clientMsgId": "ask-1"})
        start = opened.until("stream_start")
        question = _question_frame(ctx, opened, DIRECT)
        ctx.require(question["turnId"] == start["turnId"] and question["question"] == "Which workspace?"
                    and question["options"] == ["local", "remote"] and bool(question["requestId"]),
                    "the live question is bound to the direct chat turn")
        opened.until("stream_end")

    ctx.restart()
    with chat(ctx, DIRECT) as reopened:
        ctx.require(reopened.until("user_input_required") == question, "restart replays the original direct question")
        reopened.until("session_queue")
        reopened.send({"type": "user_message", "text": "10-wrong-answer", "userInputRequestId": "obsolete"})
        ctx.require(reopened.until("error")["code"] == "stale_control", "a stale question reply is refused")
        answer = {"type": "user_message", "text": "local", "clientMsgId": "answer-1",
                  "userInputRequestId": question["requestId"]}
        reopened.send(answer)
        resolved = reopened.until("user_input_resolved")
        ended = reopened.until("stream_end")
        ctx.require(resolved["requestId"] == question["requestId"] and ended["turnId"] != question["turnId"],
                    "the correct reply settles the pending question in a new turn")
        reopened.send(answer)
        reopened.until("chat_msg_meta", predicate=lambda row: row.get("clientMsgId") == "answer-1")
    with chat(ctx, DIRECT) as replay:
        rows = replay.until("chat_history")["messages"]
        ctx.require(sum(row["content"] == "local" for row in rows) == 1
                    and all(row["content"] != "10-wrong-answer" for row in rows),
                    "the answer appears once and the rejected message does not persist")
        archived = replay.until("user_input_resolved")
        ctx.require(archived["replay"] is True and archived["requestId"] == question["requestId"],
                    "the settlement itself is durable")


def _shell(ctx, session):
    response = json_response(ctx, "POST", "/api/task-shells", {"sessionId": session})
    shell = response.get("shell", response)
    ident = shell.get("id") or response.get("shellId")
    ctx.require(isinstance(ident, str) and bool(ident), "planned session opens a real task shell")
    root = f"/api/task-shells/{quote(ident, safe='')}"
    result = json_response(ctx, "GET", root)
    view = result.get("shell", result)
    ctx.require(bool(view["currentTaskId"]) and isinstance(view["cursorVersion"], int),
                "the task shell exposes its current task and cursor version")
    return root, view


def _shell_body(view, text, ident, **fields):
    return {"text": text, "clientMsgId": ident, "expectedCursorVersion": view["cursorVersion"], **fields}


def _check_task_question(ctx):
    root, owner = _shell(ctx, OWNER)
    task = owner["currentTaskId"]
    messages = root + "/messages"
    with chat(ctx, OWNER) as peer:
        peer.until("session_queue")
        json_response(ctx, "POST", messages, _shell_body(owner, "10-task-question", "10-task-question"))
        start = peer.until("stream_start")
        question = _question_frame(ctx, peer, OWNER)
        ctx.require(question["taskId"] == task == start["taskId"] and question["turnId"] == start["turnId"]
                    and bool(question["requestId"]), "the task question identifies the exact task and turn")
        peer.until("stream_end")

    ctx.restart()
    root, owner = _shell(ctx, OWNER)
    outside_root, outsider = _shell(ctx, OUTSIDER)
    ctx.require(owner["currentTaskId"] == task, "the owner shell restores the same task")
    with chat(ctx, OWNER) as peer, chat(ctx, OUTSIDER) as outside:
        replay = peer.until("user_input_required")
        ctx.require(replay["requestId"] == question["requestId"] and replay["turnId"] == question["turnId"]
                    and replay["taskId"] == task, "the original task question replays across restart")
        peer.until("session_queue")
        outside.until("session_queue")

        control = {"intent": "answer", "requestId": question["requestId"], "turnId": question["turnId"]}
        wrong = _shell_body(outsider, "10-wrong-answer", "10-wrong-owner",
                            taskId=outsider["currentTaskId"], **control)
        refused = json_response(ctx, "POST", outside_root + "/messages", wrong, status=409)
        ctx.require(refused["code"] == "stale_control", "another task cannot resolve the question")
        old = _shell_body(owner, "10-wrong-answer", "10-wrong-request", taskId=task,
                          **dict(control, requestId="obsolete"))
        refused = json_response(ctx, "POST", messages, old, status=409)
        ctx.require(refused["code"] == "stale_control", "an obsolete request ID cannot resolve the question")

        answer = _shell_body(owner, "10-task-answer", "10-task-answer", taskId=task, **control)
        receipt = json_response(ctx, "POST", messages, answer)
        observed = {}
        for _ in range(96):
            event = peer.receive()
            kind = event.get("type")
            if kind in ("stream_start", "user_input_resolved"):
                observed[kind] = event
            if kind in ("stream_end", "__closed__"):
                break
        ctx.require(set(observed) == {"stream_start", "user_input_resolved"},
                    "the legal response starts a real task turn and resolves the question")
        resolved, start = observed["user_input_resolved"], observed["stream_start"]
        input_row = _wait_input(ctx, OWNER, "10-task-answer")
        ctx.require(resolved["requestId"] == question["requestId"] and resolved["taskId"] == start["taskId"] == task
                    and input_row["turn"] == start["turnId"] != question["turnId"],
                    "resolution ties the original request to the new turn in the same task")
        ctx.require(json_response(ctx, "POST", messages, answer) == receipt, "replayed response returns its original receipt")

    for shell, task_id, expected in ((root, task, 1), (outside_root, outsider["currentTaskId"], 0)):
        detail = json_response(ctx, "GET", f"{shell}/tasks/{quote(task_id, safe='')}")
        rows = detail["messages"]
        ctx.require(sum(row.get("content") == "10-task-answer" for row in rows) == expected
                    and all(row.get("content") != "10-wrong-answer" for row in rows),
                    "task history has one admitted answer and no rejected messages")
    ctx.require(not _inputs(ctx, OWNER, "10-wrong-answer") and not _inputs(ctx, OUTSIDER, "10-wrong-answer"),
                "neither rejected response reached a provider turn")


def _db_row(ctx, kind, ident):
    table, collection = {
        "wait": ("orchestration_waits", "waits"),
        "outbox": ("orchestration_outbox", "outbox"),
    }[kind]
    path = ctx.state / "orchestration.sqlite"
    with closing(sqlite3.connect(str(path), timeout=2)) as connection:
        connection.execute("PRAGMA query_only = ON")
        rows = connection.execute(
            f"SELECT CASE WHEN t.body_ref=1 THEN COALESCE("
            f"(SELECT b.data_json FROM orchestration_record_bodies AS b "
            f"WHERE b.collection=? AND b.record_key=t.id), t.data_json) "
            f"ELSE t.data_json END FROM {table} AS t WHERE t.id=?",
            (collection, ident),
        ).fetchall()
    ctx.require(len(rows) <= 1, f"{kind} {ident} has a unique durable row")
    return json.loads(rows[0][0]) if rows else None


def _register_callback(ctx, reason):
    registered = _private_json(ctx, "POST", WAIT, {"mode": "callback", "reason": reason})
    path = f"/api/wait/{quote(registered['id'], safe='')}/resolve"
    callback = urlsplit(registered["callbackUrl"])
    token = parse_qs(callback.query).get("token", [None])[0]
    ctx.require(registered["status"] == "pending" and callback.path == path
                and isinstance(token, str) and bool(token) and token == registered["token"],
                "a pending wait returns a callback scoped to its own ID")
    return registered["id"], token


def _callback(ctx, ident, data, *, query=None, header=None, body=None, status=200):
    target = f"/api/wait/{quote(ident, safe='')}/resolve"
    if query is not None:
        target += "?" + urlencode({"token": query})
    headers = {"Host": "wait.fixture.invalid"}
    if header is not None:
        headers["x-wait-token"] = header
    payload = {"data": data}
    if body is not None:
        payload["token"] = body
    return _private_json(ctx, "POST", CALLBACK_ROUTE, payload, target=target,
                         headers=headers, auth=False, status=status)


def _delivered(ctx, ident, marker):
    def delivered():
        row = _db_row(ctx, "outbox", ident)
        return row if row and row["state"] == "delivered" else None

    ctx.wait(delivered, f"outbox row {ident} reaches delivered", timeout=12, interval=0.2)
    return _wait_input(ctx, OWNER, marker)


def _tokens_absent(ctx, *tokens):
    for path in (ctx.trace, ctx.home / "delivery-provider.jsonl", *ctx.root.glob("gateway-*.log"),
                 *(ctx.root / "http").iterdir()):
        if path.is_file():
            raw = path.read_bytes()
            ctx.require(all(token.encode() not in raw for token in tokens),
                        "the evidence files omit callback credentials")


def _check_callback(ctx, expired):
    ident, token = _register_callback(ctx, "fixture callback")
    ctx.restart()
    rows = _private_json(ctx, "GET", WAITS)["waits"]
    ctx.require(any(row["id"] == ident and row["status"] == "pending" for row in rows),
                "the pending callback remains visible after restart")
    stored = _db_row(ctx, "wait", ident)
    ctx.require(stored["callbackTokenHash"] == sha256(token.encode()).hexdigest()
                and token not in json.dumps(stored), "SQLite retains the callback hash without the raw token")

    marker = "10-callback-nonce"
    payload = {"nonce": marker}
    invalid = _callback(ctx, ident, payload, query="wrong", header=token, body=token, status=403)
    ctx.require(invalid["code"] == "invalid_token", "the invalid query token wins over header and body")
    invalid = _callback(ctx, ident, payload, header="wrong", body=token, status=403)
    ctx.require(invalid["code"] == "invalid_token", "the invalid header token wins over the body")
    resolved = _callback(ctx, ident, payload, query=token, header="wrong", body="wrong")
    outbox = f"wait:{ident}"
    ctx.require(resolved["status"] == "resolved" and resolved["outboxId"] == outbox,
                "the authorized callback resolves one durable outbox identity")
    for source in ({"header": token, "body": "wrong"}, {"body": token}):
        same = _callback(ctx, ident, payload, **source)
        ctx.require(same["duplicate"] is True and same["outboxId"] == outbox,
                    "the same callback payload is idempotent using the other token sources")
    conflict = _callback(ctx, ident, {"nonce": "changed"}, query=token, status=409)
    ctx.require(conflict["code"] == "payload_conflict", "a different payload cannot change the resolved wait")

    expired_id, expired_token = expired
    refused = _callback(ctx, expired_id, payload, query=expired_token, status=400)
    ctx.require(refused["code"] == "not_pending" and _db_row(ctx, "outbox", f"wait:{expired_id}") is None,
                "an imported expired v3 wait has no delivery")
    cancelled, cancel_token = _register_callback(ctx, "fixture cancellation")
    cancel = json_response(ctx, "DELETE", f"/api/wait/{quote(cancelled, safe='')}")
    ctx.require(cancel["status"] == "cancelled", "the callback wait can be cancelled")
    refused = _callback(ctx, cancelled, {"nonce": "10-late-nonce"}, query=cancel_token, status=400)
    ctx.require(refused["code"] == "not_pending" and _db_row(ctx, "outbox", f"wait:{cancelled}") is None,
                "a late callback does not enqueue work")

    delivery = _delivered(ctx, outbox, marker)
    ctx.restart()
    ctx.require(_db_row(ctx, "outbox", outbox)["state"] == "delivered"
                and _inputs(ctx, OWNER, marker) == [delivery] and not _inputs(ctx, OWNER, "10-late-nonce"),
                "restart retains one delivery and does not launch the cancelled wait")
    _tokens_absent(ctx, token, expired_token, cancel_token)


def _check_delay_and_poll(ctx):
    delay = _private_json(ctx, "POST", WAIT, {"mode": "delay", "delaySec": 3, "reason": "10-delay-nonce"})
    ctx.require(delay["status"] == "pending" and bool(delay["dueAt"]), "the delay wait has a durable deadline")
    ctx.restart()
    _delivered(ctx, f"wait:{delay['id']}", "10-delay-nonce")

    entered, release = threading.Event(), threading.Event()

    def probe(request):
        if request.command != "GET" or request.path != "/ready":
            mock_json(request, {"error": "unknown fixture request"}, status=404)
            return
        entered.set()
        release.wait(6)
        mock_json(request, {"value": "10-poll-nonce"})

    with ctx.fixture(probe) as origin:
        wait = _private_json(ctx, "POST", WAIT, {"mode": "poll", "pollUrl": origin + "/ready",
                                                 "untilContains": "10-poll-nonce", "intervalSec": 3, "maxChecks": 3})
        try:
            ctx.wait(entered.is_set, "the real poll reaches the loopback server", timeout=10, interval=0.2)
            row = _db_row(ctx, "wait", wait["id"])
            ctx.require(row["status"] == "pending" and bool(row["metadata"]["pollLeaseId"]),
                        "the Rust worker durably claims the poll before reading its result")
        finally:
            release.set()
        _delivered(ctx, f"wait:{wait['id']}", "10-poll-nonce")
    row = _db_row(ctx, "wait", wait["id"])
    ctx.require(row["status"] == "resolved" and row["metadata"]["checks"] == 1,
                "one provider delivery follows one successful probe")


def _job(ctx, label, marker):
    mover = ctx.bin / "mv"
    if not mover.is_file():
        executable = shutil.which("mv", path="/usr/bin:/bin")
        if not executable:
            ctx.block("the detached process wrapper requires the system mv for its completion marker")
        mover.symlink_to(executable)
        ctx.event("fixture-system-command", name="mv", path=executable)
    gate = ctx.root / (label + "-release")
    launches = ctx.root / (label + "-launches")
    ctx.cleanup.callback(gate.touch)
    # The bounded file gate keeps the child live across gateway restart.
    command = (
        f"printf 'started\\n' >> {shlex.quote(str(launches))}; i=0; "
        f"while [ ! -f {shlex.quote(str(gate))} ]; do "
        '[ "$i" -lt 300 ] || exit 2; /bin/sleep 0.1; i=$((i+1)); done; '
        f"printf %s {shlex.quote(marker)}"
    )
    request = {"command": command, "label": label, "idempotencyKey": label}
    job = json_response(ctx, "POST", DETACHED, request)
    ctx.require(job["executionKind"] == "detached_process" and bool(job["taskId"]) and bool(job["operationId"]),
                "the detached admission returns task and operation identities")
    path = f"/api/detached/{quote(job['taskId'], safe='')}"
    ctx.wait(lambda: launches.is_file() and launches.read_text(encoding="utf-8").splitlines() == ["started"],
             "exactly one real shell reached the job gate", interval=0.2)
    return request, job, path, gate, launches


def _completed_job(ctx, path, job, marker):
    def completed():
        row = json_response(ctx, "GET", path)
        return row if row["done"] else None

    row = ctx.wait(completed, "the actual background process completes", timeout=12, interval=0.2)
    ctx.require(row["operationId"] == job["operationId"] and row["exitCode"] == 0 and row["logTail"] == marker,
                "the completed process retains its original identity and exact output")
    return row


def _check_detached_restart(ctx):
    marker = "10-detached-nonce"
    request, job, path, gate, launches = _job(ctx, "10-detached", marker)
    try:
        old = json_response(ctx, "GET", path)
        ctx.require(old["running"] is True and type(old["pid"]) is int, "the gated job is alive before restart")
        original = ctx.current_gateway
        ctx.restart(detached_pid=old["pid"])
        replacement = ctx.current_gateway
        ctx.require(original.child.poll() == 0 and replacement.child.pid != original.child.pid
                    and old["pid"] in replacement.adopted_groups.get(old["pid"], {}),
                    "the replacement monitor takes over the verified job group after the old gateway exits")
        recovered = json_response(ctx, "GET", path)
        ctx.require(recovered["running"] is True and recovered["pid"] == old["pid"]
                    and recovered["operationId"] == job["operationId"], "restart observes the same live job and PID")
        duplicate = json_response(ctx, "POST", DETACHED, request)
        ctx.require(duplicate["duplicate"] is True and duplicate["taskId"] == job["taskId"]
                    and duplicate["operationId"] == job["operationId"], "retry keeps the admitted job identity")
    finally:
        gate.touch()
    _completed_job(ctx, path, job, marker)
    outbox = f"operation:{job['operationId']}:result"
    delivery = _delivered(ctx, outbox, marker)
    ctx.restart()
    _completed_job(ctx, path, job, marker)
    ctx.require(launches.read_text(encoding="utf-8").splitlines() == ["started"]
                and _inputs(ctx, OWNER, marker) == [delivery]
                and _db_row(ctx, "outbox", outbox)["state"] == "delivered",
                "one process launch and one provider delivery survive restart")
    json_response(ctx, "GET", "/api/detached/missing-job", status=404)


def _check_detached_ack(ctx):
    root, owner = _shell(ctx, OWNER)
    outsider_root, outsider = _shell(ctx, OUTSIDER)
    with chat(ctx, OWNER) as peer:
        peer.until("session_queue")
        json_response(ctx, "POST", root + "/messages", _shell_body(owner, "10-hold-ack", "10-hold-ack"))
        peer.until("stream_start")
        _wait_input(ctx, OWNER, "10-hold-ack")

        marker = "10-withdrawn-nonce"
        _, job, path, gate, _ = _job(ctx, "10-acknowledge", marker)
        poll = None
        try:
            poll = _private_json(ctx, "POST", WAIT, {
                "mode": "poll", "pollUrl": f"http://127.0.0.1:{ctx.port}{path}",
                "untilContains": marker, "intervalSec": 30, "maxChecks": 3,
            })
        finally:
            gate.touch()
        _completed_job(ctx, path, job, marker)
        outbox = f"operation:{job['operationId']}:result"
        ctx.wait(lambda: _db_row(ctx, "outbox", outbox), "the pending detached outbox row is durable", interval=0.2)
        ctx.require(_db_row(ctx, "outbox", outbox)["state"] == "pending", "the owner's live turn holds the FIFO")
        write_json(ctx.home / "delivery-ack.json", {"operation": job["operationId"]})
        json_response(ctx, "POST", outsider_root + "/messages",
                      _shell_body(outsider, "10-outsider-read", "10-outsider-read"))

        def acknowledgements():
            rows = _trace(ctx)
            if any(row["kind"] == "router-unavailable" and row.get("tool") == "detached_result" for row in rows):
                ctx.block("detached result ACK requires turn-scoped Router dispatch")
            results = {row["label"]: row for row in rows if row["kind"] == "detached-call"}
            return results if set(results) == {"owner-read", "wrong-version", "withdraw", "retry-withdraw",
                                                  "outsider-read"} else None

        calls = ctx.wait(acknowledgements, "owner and outsider exercise the Router result API",
                         timeout=12, interval=0.2)
        read = calls["owner-read"]
        ctx.require(read["status"] == 200 and read["operation"] == job["operationId"]
                    and read["phase"] == "completed" and read["expected_output"] and read["exit_code"] == 0
                    and isinstance(read["version"], str) and len(read["version"]) == 64
                    and read["session"] == OWNER and calls["outsider-read"]["session"] == OUTSIDER
                    and bool(calls["outsider-read"]["turn"]) and read["turn"] != calls["outsider-read"]["turn"],
                    "scoped owner reads the completed result and returns its version")
        ctx.require(calls["outsider-read"]["status"] == 404
                    and calls["outsider-read"]["code"] == "detached_operation_not_found",
                    "the outsider's own lease is unable to read the operation")
        wrong = calls["wrong-version"]
        ctx.require(wrong["status"] == 409 and wrong["code"] == "detached_result_version_mismatch",
                    "an incorrect version cannot acknowledge the result")
        for label in ("withdraw", "retry-withdraw"):
            ctx.require(calls[label]["status"] == 200 and calls[label]["notification"] == "withdrawn",
                        "the correct acknowledgement withdraws the result idempotently")
        peer.until("stream_end")
        (ctx.home / "delivery-ack-ended").touch()

        def retired_reply():
            return next((row for row in _trace(ctx) if row["kind"] == "retired-router-lease"), None)

        retired = ctx.wait(retired_reply, "the ended provider turn can no longer use its original lease",
                           timeout=12, interval=0.2)
        ctx.require(retired["status"] in (401, 403), "the original lease is rejected after the owner turn ends")

    ctx.restart()
    saved = _db_row(ctx, "outbox", outbox)
    ctx.require(saved["state"] == "cancelled" and saved["acknowledgedResultHash"] == read["version"]
                and _db_row(ctx, "wait", poll["id"])["status"] == "cancelled"
                and not _inputs(ctx, OWNER, marker),
                "restart preserves the withdrawn result and cancels the paired poll without provider delivery")
    ctx.event("delivery-router-checked", evidence=True, operation=job["operationId"],
              fixtureLog="home/delivery-provider.jsonl", notification="withdrawn")


def run(ctx):
    expired = _seed(ctx)
    with ctx.case(QUESTION):
        _check_direct_question(ctx)
    with ctx.case("task-first-question", covers=(QUESTION,)):
        _check_task_question(ctx)
    with ctx.case(BACKGROUND):
        _check_callback(ctx, expired)
    with ctx.case("background-delay-and-poll", covers=(BACKGROUND,)):
        _check_delay_and_poll(ctx)
    with ctx.case("detached-running-restart", covers=(BACKGROUND,)):
        _check_detached_restart(ctx)
    with ctx.case("detached-result-acknowledge", covers=(BACKGROUND,)):
        _check_detached_ack(ctx)
