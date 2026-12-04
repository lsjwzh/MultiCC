"""Real machine pairing, transport and durable dispatch between isolated Rust gateways."""

from contextlib import contextmanager
from http import client
import json
import re
import sys
import time
from urllib.parse import quote, urlencode

from harness import Blocked, Context, HOST_ERRORS, RESPONSE_LIMIT
from wire import WebSocket, write_json


MACHINES = "/api/machines"
SELF = MACHINES + "/self"
GRANTS = MACHINES + "/grants"
CROSS = "/api/cross-machine"
TARGET = "16-worker"
CHAT = "/ws/chat"
TICKET_TTL_MS = 30_000
HISTORY = "16-history-from-b"
OPERATION = "op_16_fixture"
CANCEL = "op_16_cancel"
RESULT = "16-receipt-from-b"

# The external Claude peer uses only the live turn's Router capability. Its
# trace contains the operation ID and call outcome, never headers or prompts.
CLAUDE = r'''
from http import client
import json
import os
from pathlib import Path
import re
import sys
from urllib.parse import urlsplit

trace = Path(os.environ["HOME"]) / "16-provider.jsonl"

def record(**row):
    with trace.open("a", encoding="utf-8") as stream:
        stream.write(json.dumps(row) + "\n")

def emit(event):
    print(json.dumps(event), flush=True)

def receipt(operation):
    base = urlsplit(os.environ.get("MULTICC_BASE_URL", ""))
    capability = os.environ.get("MULTICC_ROUTER_CAPABILITY")
    if (base.scheme, base.hostname) != ("http", "127.0.0.1") or not base.port or not capability:
        record(operation=operation, phase="router-unavailable")
        return False
    connection = client.HTTPConnection("127.0.0.1", base.port, timeout=8)
    try:
        connection.request("POST", "/api/internal/router-tools/dispatch_slave",
                           json.dumps({"arguments": {"operation_id": operation,
                                                     "status": "completed", "result": "16-receipt-from-b"}}),
                           {"Content-Type": "application/json", "x-multicc-router-capability": capability})
        response = connection.getresponse()
        value = json.load(response)
        ok = response.status == 200 and value.get("ok") is True
        record(operation=operation, phase="receipt", status=response.status, ok=ok)
        return ok
    except (OSError, ValueError, client.HTTPException):
        record(operation=operation, phase="router-transport-error")
        return False
    finally:
        connection.close()

for line in sys.stdin:
    event = json.loads(line)
    if event.get("request", {}).get("subtype") in ("initialize", "interrupt"):
        emit({"type": "control_response", "response": {
            "subtype": "success", "request_id": event["request_id"]}})
    if event.get("type") != "user":
        continue
    content = event["message"]["content"]
    prompt = content if isinstance(content, str) else "".join(
        part.get("text", "") for part in content if part.get("type") == "text")
    match = re.search(r'dispatch_slave\(\{operation_id:"(op_16_(?:fixture|cancel))"', prompt)
    if match:
        operation = match.group(1)
        record(operation=operation, phase="started")
        if operation == "op_16_cancel":
            emit({"type": "stream_event", "event": {"type": "content_block_delta",
                  "index": 0, "delta": {"type": "text_delta", "text": "16-worker-holding"}}})
            continue
        if not receipt(operation):
            emit({"type": "result", "subtype": "error_during_execution", "is_error": True,
                  "errors": ["16 fixture could not submit a scoped receipt"]})
            continue
    emit({"type": "assistant", "message": {
        "content": [{"type": "text", "text": "16-fixture-answer"}]}})
    emit({"type": "result", "subtype": "success", "is_error": False, "usage": {}})
'''


class Peer(Context):
    def __init__(self, parent, name):
        self.parent = parent
        self.name = name
        self.bound_port = None
        root = parent.root / name
        root.mkdir()
        super().__init__(root, parent.config, parent.here)
        self.managed = parent.managed

    def event(self, kind, *, evidence=False, **data):
        if kind == "product-process":
            data["args"] = data["args"].split(" --mcp-config", 1)[0]
        self.parent.event(kind, evidence=evidence, machine=self.name, **data)

    def spawn(self, name, command, *, cwd=None, env=None):
        if self.bound_port is not None:
            # The peer registry must still point to the same origin after a restart.
            command = [arg for arg in command if arg != "--ephemeral-loopback"]
            env = dict(env or {}, PORT=str(self.bound_port))
        return super().spawn(f"{self.name}-{name}", command, cwd=cwd, env=env)

    def gateway(self, *, env=None):
        super().gateway(env=env)
        if self.bound_port is not None and self.port != self.bound_port:
            raise AssertionError("machine gateway must restart on its paired loopback port")
        self.bound_port = self.port
        return self

    def http(self, *args, **kwargs):
        # Inherited gateway readiness probes need no credential. Case traffic
        # uses the private client below because the default recorder saves bodies.
        return super().http(*args, **dict(kwargs, auth=False))

    @property
    def origin(self):
        return f"http://127.0.0.1:{self.port}"


@contextmanager
def _response(ctx, peer, method, path, body=None, *, status=200, auth=True, headers=None):
    fields = {"Accept": "application/json"}
    if auth:
        fields["X-Access-Token"] = peer.token
    fields.update(headers or {})
    if body is not None:
        fields["Content-Type"] = "application/json"
        body = json.dumps(body).encode()
    conn = client.HTTPConnection("127.0.0.1", peer.port, timeout=20)
    try:
        try:
            conn.request(method, path, body=body, headers=fields)
            reply = conn.getresponse()
            ctx.event("machine-http-status", evidence=True, machine=peer.name, method=method,
                      route=path, status=reply.status)
            with reply:
                if reply.status == 503:
                    value = _read_json(reply)
                    if isinstance(value, dict) and value.get("code") in HOST_ERRORS:
                        ctx.block(f"{method} {path} requires the integrated Rust machine route")
                ctx.require(reply.status == status,
                            f"{method} {path} returned HTTP {reply.status}, expected {status}")
                yield reply
        except (OSError, ValueError, client.HTTPException) as error:
            raise AssertionError(f"{method} {path} transport failed ({type(error).__name__})") from None
    finally:
        conn.close()


def _read_json(reply):
    raw = reply.read(RESPONSE_LIMIT + 1)
    if len(raw) > RESPONSE_LIMIT:
        raise AssertionError("machine JSON response exceeded the body limit")
    return json.loads(raw)


def _json(ctx, *args, **kwargs):
    with _response(ctx, *args, **kwargs) as reply:
        return _read_json(reply)


class SocketEvidence:
    def __init__(self, ctx, peer):
        self.ctx = ctx
        self.port = peer.port

    def event(self, kind, *, evidence=False, **data):
        if kind == "ws-upgrade-response":
            fields = data["status"].split()
            code = int(fields[1]) if len(fields) > 1 and fields[1].isdecimal() else None
            self.ctx.event("machine-ws-upgrade", evidence=evidence, scenario=data["protocol"],
                           status=code)
        elif kind == "ws-close":
            self.ctx.event("machine-ws-close", evidence=evidence, scenario=data["protocol"],
                           code=data["code"])
        elif kind == "ws-receive":
            frame = data["body"].get("type")
            self.ctx.event("machine-ws-frame", evidence=evidence, scenario=data["protocol"],
                           frame=frame if frame in ("chat_history", "assistant", "pong", "stream_end") else "other")

    def block(self, _reason):
        self.ctx.block("the production machine WebSocket requires the integrated Rust route")


def _socket(ctx, peer, path, label, *, headers=None):
    try:
        return WebSocket(SocketEvidence(ctx, peer), path, label=label, headers=headers)
    except Blocked:
        raise
    except Exception as error:
        raise AssertionError(f"{label} WebSocket upgrade failed ({type(error).__name__})") from None


def _seed_worker(ctx, peer):
    peer._setup_host()
    if not (peer.bin / "git").is_file():
        ctx.block("the remote task-shell fixture requires the isolated Git executable")
    peer.command("16-git-init", ["git", "init", "-b", "main"])
    peer.command("16-git-baseline", ["git", "commit", "--allow-empty", "-m", "fixture"])
    write_json(peer.state / "directories.json", [
        {"id": "16-dir", "name": "16 fixture", "path": str(peer.work), "baseBranch": "main"},
    ])
    write_json(peer.state / "sessions.json", [
        {"id": TARGET, "label": TARGET, "dirId": "16-dir", "kind": "chat", "cli": "claude",
         "workspaceState": "planned", "branch": f"multicc/{TARGET}",
         "worktreePath": str(peer.work / ".multicc-worktrees" / TARGET)},
    ])
    fixture = peer.root / "16-claude"
    fixture.write_text(f"#!{sys.executable}\n{CLAUDE}", encoding="utf-8")
    fixture.chmod(0o700)
    peer.expose("claude", fixture)
    peer.gateway(env={"MULTICC_CLAUDE_BIN": str(fixture)})


def _pair(ctx, a, b):
    first = _json(ctx, a, "GET", SELF)
    second = _json(ctx, b, "GET", SELF)
    ctx.require(bool(first["id"]) and bool(second["id"]) and first["id"] != second["id"]
                and a.port != b.port and a.token != b.token,
                "the two loopback gateways have independent identities and credentials")
    direct = {"ownerId": first["id"], "name": "A"}
    for headers in ({}, {"X-Access-Token": a.token}, {"Authorization": f"Bearer {b.token}"}):
        _json(ctx, b, "POST", MACHINES + "/pair", direct, status=403, auth=False, headers=headers)
    denied = _json(ctx, b, "POST", MACHINES + "/pair", direct, status=403,
                   headers={"Sec-Fetch-Site": "cross-site"})
    ctx.require(denied.get("code") == "machine_cross_site_denied",
                "cross-site pairing is refused even with B's valid access token")
    ctx.require(_json(ctx, b, "GET", GRANTS)["grants"] == [],
                "rejected pairing requests created no grants")
    paired = _json(ctx, a, "POST", MACHINES,
                   {"origin": b.origin, "name": "B", "password": b.token, "expectedId": second["id"]})
    ctx.require(paired["id"] == second["id"] and paired["name"] == "B" and paired["origin"] == b.origin,
                "A stores the peer with B's verified identity and origin")
    grants = _json(ctx, b, "GET", GRANTS)["grants"]
    ctx.require(len(grants) == 1 and grants[0]["ownerId"] == first["id"] and bool(grants[0]["id"]),
                "B issued A exactly one grant")
    return first["id"], second["id"], grants[0]["id"]


def _history(ctx, b):
    opened = _json(ctx, b, "POST", "/api/task-shells", {"sessionId": TARGET})
    shell = opened.get("id") or opened.get("shellId") or opened.get("shell", {}).get("id")
    ctx.require(bool(shell), "the dispatch target is bound to a real task shell")
    with _socket(ctx, b, f"{CHAT}?session={TARGET}", "direct-history",
                 headers={"X-Access-Token": b.token}) as ws:
        ws.until("session_queue")
        receipt = _json(ctx, b, "POST", f"/api/task-shells/{quote(shell, safe='')}/messages",
                        {"text": HISTORY, "clientMsgId": HISTORY})
        task = receipt.get("taskId")
        ctx.require(receipt.get("sessionId") == TARGET and isinstance(task, str) and bool(task),
                    "the public task-shell receipt identifies B's dispatchable execution and task")
        ws.until("assistant")
        ws.until("stream_end")
    return task


def _ticket(ctx, a, machine, sensitive):
    requested_at = time.time_ns() // 1_000_000
    minted = _json(ctx, a, "POST", f"{MACHINES}/{machine}/ws-ticket", {"path": f"{CHAT}?session={TARGET}"})
    received_at = time.time_ns() // 1_000_000
    token = minted.get("ticket")
    if isinstance(token, str) and token:
        sensitive.add(token)
    expires = minted.get("expiresAt")
    proxy_path = f"/ws/machines/{machine}"
    ctx.require(isinstance(token, str) and bool(token) and minted.get("path") == CHAT
                and minted.get("proxyPath") == proxy_path,
                "A issues a ticket bound to the requested chat transport")
    ctx.require(type(expires) in (int, float) and expires > received_at
                and requested_at <= expires - TICKET_TTL_MS <= received_at,
                "A's ticket expires 30,000 ms after its issuance during the HTTP request")
    return f"{proxy_path}?{urlencode({'ticket': token})}", expires


def _check_chat(ctx, a, url):
    with _socket(ctx, a, url, "paired-chat") as ws:
        history = ws.until("chat_history")["messages"]
        ctx.require(any(row.get("role") == "user" and row.get("content") == HISTORY for row in history),
                    "A's real WebSocket receives B's persisted task chat history")
        ws.send({"type": "ping"})
        ctx.require(ws.until("pong").get("type") == "pong",
                    "B's chat pong traveled back through A's machine WebSocket")


def _rejected_ticket(ctx, a, url, label):
    with _socket(ctx, a, url, label) as ws:
        ctx.require(ws.until("__closed__")["code"] == 4003, f"{label} ticket closes with 4003")


def _proxy(machine, path):
    return f"{MACHINES}/{machine}/proxy{path}"


def _dispatch(ctx, a, proxy, operation):
    return _json(ctx, a, "GET", f"{proxy}/dispatches/{operation}")["dispatch"]


def _provider_events(b, operation, phase):
    path = b.home / "16-provider.jsonl"
    if not path.is_file():
        return []
    rows = (json.loads(line) for line in path.read_text(encoding="utf-8").split("\n")[:-1])
    return [row for row in rows if row["operation"] == operation and row["phase"] == phase]


def _sse_frame(reply):
    event, data = None, []
    for _ in range(128):
        line = reply.readline(65537)
        if not line or len(line) > 65536:
            raise AssertionError("receipt stream ended early or returned an oversized event")
        line = line.decode("utf-8").rstrip("\r\n")
        if not line:
            return event, json.loads("\n".join(data)) if data else None
        if line.startswith(":"):
            event = line[1:].strip()
        elif line.startswith("event:"):
            event = line[6:].strip()
        elif line.startswith("data:"):
            data.append(line[5:].lstrip(" "))
    raise AssertionError("receipt stream exceeded the frame line limit")


@contextmanager
def _sse(ctx, a, proxy):
    with _response(ctx, a, "GET", f"{proxy}/receipts/stream",
                   headers={"Accept": "text/event-stream"}) as reply:
        ctx.require(reply.getheader("Content-Type", "").startswith("text/event-stream"),
                    "A's HTTP proxy returns a live SSE response")
        ctx.require(_sse_frame(reply) == ("connected", None), "B's SSE connection frame reached A")
        yield reply


def _receipt(ctx, stream, operation):
    for _ in range(12):
        event, row = _sse_frame(stream)
        if event == "receipt" and isinstance(row, dict) and row.get("operationId") == operation:
            ctx.require(row.get("terminal") is True and type(row.get("settle")) is int and row["settle"] > 0,
                        "receipt contains a terminal status and positive settlement version")
            ctx.event("machine-terminal-receipt", evidence=True, operation=operation, settle=row["settle"])
            return row
    raise AssertionError("SSE did not deliver the requested dispatch receipt")


def _check_dispatch(ctx, a, b, machine, task):
    proxy = _proxy(machine, CROSS)
    targets = _json(ctx, a, "GET", f"{proxy}/targets")
    ctx.require(any(row.get("id") == TARGET for row in targets["sessions"]),
                "A's machine proxy lists B's dispatchable task execution")
    request = {"operationId": OPERATION, "idempotencyKey": "fixture-16", "mode": "async",
               "message": "16-complete-via-dispatch-slave", "targetSessionId": TARGET}
    with _sse(ctx, a, proxy) as stream:
        admitted = _json(ctx, a, "POST", f"{proxy}/dispatches", request)
        ctx.require(admitted["operationId"] == OPERATION and admitted.get("duplicate") is False
                    and admitted.get("targetSessionId") == TARGET
                    and admitted.get("executionSessionId") == TARGET and admitted.get("taskId") == task,
                    "the fresh operation is bound to B's task execution")
        ctx.require(_dispatch(ctx, a, proxy, OPERATION)["operationId"] == OPERATION,
                    "A can read the admitted operation through the machine proxy")
        duplicate = _json(ctx, a, "POST", f"{proxy}/dispatches", request)
        ctx.require(duplicate["operationId"] == OPERATION and duplicate.get("duplicate") is True,
                    "the same request returns the same operation with duplicate=true")
        conflict = _json(ctx, a, "POST", f"{proxy}/dispatches", dict(request, message="16-conflict"), status=409)
        ctx.require(conflict.get("code") == "idempotency_conflict",
                    "changing the message under the same key cannot alter the dispatch")
        hops = _json(ctx, a, "POST", f"{proxy}/dispatches", dict(request, machine_id=machine), status=400)
        ctx.require(hops.get("code") == "cross_machine_multihop_denied",
                    "B rejects the attempt to forward the dispatch another hop")

        def routed():
            if _provider_events(b, OPERATION, "router-unavailable"):
                ctx.block("B's live dispatch turn lacks the integrated Router capability")
            return _provider_events(b, OPERATION, "receipt")

        calls = ctx.wait(routed, "B's real CLI submits dispatch_slave", timeout=16)
        ctx.require(len(calls) == 1 and calls[0]["status"] == 200 and calls[0]["ok"] is True,
                    "B's live turn received a successful, capability-bound dispatch_slave response")
        done = _receipt(ctx, stream, OPERATION)
        ctx.require(done["status"] == "completed" and done["result"].get("text") == RESULT
                    and done["result"].get("source") == "dispatch_slave",
                    "A's open SSE stream received the completed receipt produced by B's actual CLI turn")

    hold = dict(request, operationId=CANCEL, idempotencyKey="fixture-16-cancel", message="16-hold-for-cancel")
    _json(ctx, a, "POST", f"{proxy}/dispatches", hold)
    ctx.wait(lambda: _provider_events(b, CANCEL, "started"), "B's cancel target starts its live CLI turn")
    running = _dispatch(ctx, a, proxy, CANCEL)
    ctx.require(running["status"] == "running" and running["terminal"] is False,
                "the cancel request will address an already running operation")
    cancelled = _json(ctx, a, "POST", f"{proxy}/dispatches/{CANCEL}/cancel",
                      {"reason": "fixture cancellation", "cancelRunning": True})
    ctx.require(cancelled["operationId"] == CANCEL and cancelled.get("ok") is True,
                "the remote cancel API accepted the running operation")
    stopped = ctx.wait(lambda: _terminal_dispatch(ctx, a, proxy, CANCEL), "B settles the cancelled dispatch")
    ctx.require(stopped["status"] == "cancelled", "B reports the live dispatch as terminal and cancelled")

    b.restart()
    with _sse(ctx, a, proxy) as stream:
        recovered = _receipt(ctx, stream, OPERATION)
    ctx.require(recovered["settle"] == done["settle"] and recovered["result"] == done["result"]
                and recovered["status"] == "completed",
                "B restart replays the same unacknowledged operation, result and settlement")

    ack = {"operationId": OPERATION, "settle": done["settle"]}
    for _ in range(2):
        confirmed = _json(ctx, a, "POST", f"{proxy}/receipts/ack", ack)
        ctx.require(confirmed.get("ok") is True and confirmed.get("operationId") == OPERATION
                    and confirmed.get("ackedSettle") == done["settle"],
                    "acknowledging the same operation and settlement is idempotent")
    b.restart()
    with _sse(ctx, a, proxy) as stream:
        # B emits this heartbeat after the initial replay batch. An empty
        # response or read timeout would not prove that replay finished.
        for _ in range(12):
            event, row = _sse_frame(stream)
            if event == "heartbeat":
                break
            if event == "receipt":
                ctx.require(row.get("operationId") != OPERATION, "B did not replay the acknowledged receipt")
        else:
            raise AssertionError("SSE did not deliver B's replay boundary heartbeat")
        ctx.event("machine-sse-heartbeat", evidence=True, phase="after-ack-restart")
    ctx.require(len(_provider_events(b, OPERATION, "started")) == 1,
                "repeated requests and restarts did not start another CLI turn for the original operation")


def _terminal_dispatch(ctx, a, proxy, operation):
    row = _dispatch(ctx, a, proxy, operation)
    return row if row.get("terminal") is True else None


def _check_revoke(ctx, a, b, machine, sensitive):
    denied = _json(ctx, b, "GET", CROSS + "/targets", status=403)
    ctx.require(denied.get("code") == "machine_grant_required",
                "B's local access token alone cannot query cross-machine targets")
    denied = _json(ctx, a, "GET", _proxy(machine, GRANTS), status=403)
    ctx.require(denied.get("code") == "machine_path_denied", "A's grant cannot list B's machine grants")

    expiry_url, expires = _ticket(ctx, a, machine, sensitive)
    ctx.wait(lambda: time.time() * 1000 > expires + 100,
             "the unused machine ticket reaches its advertised expiry", timeout=45, interval=0.2)
    _rejected_ticket(ctx, a, expiry_url, "expired")

    unused, _ = _ticket(ctx, a, machine, sensitive)
    # The public self-disconnect route revokes B's grant without putting the
    # private grant identifier into a request path or a gateway access log.
    removed = _json(ctx, a, "DELETE", _proxy(machine, MACHINES + "/connection"))
    ctx.require(removed.get("ok") is True and _json(ctx, b, "GET", GRANTS)["grants"] == [],
                "B revoked A's grant through the production connection endpoint")
    _rejected_ticket(ctx, a, unused, "revoked-unused")
    _json(ctx, a, "GET", _proxy(machine, SELF), status=403)
    _json(ctx, a, "GET", _proxy(machine, CROSS + "/targets"), status=403)
    b.restart()
    ctx.require(_json(ctx, b, "GET", GRANTS)["grants"] == [],
                "B's revoked grant stays deleted after restart")
    _json(ctx, a, "GET", _proxy(machine, SELF), status=403)


def _check_redaction(ctx, a, b, sensitive):
    markers = [value.encode() for value in sensitive]
    paths = [ctx.trace, *a.root.glob("*.log"), *b.root.glob("*.log"),
             *(a.root / "http").iterdir(), *(b.root / "http").iterdir()]
    for path in paths:
        raw = path.read_bytes()
        ctx.require(all(marker not in raw for marker in markers)
                    and re.search(rb"mcg_[0-9a-f]{48}", raw) is None,
                    f"{path.relative_to(ctx.root)} omits access tokens, tickets and machine grants")


def run(ctx):
    a, b = Peer(ctx, "a"), Peer(ctx, "b")
    sensitive = {a.token, b.token}
    pairing = None
    with ctx.case("machine-pair-transport"):
        a.gateway()
        _seed_worker(ctx, b)
        pairing = _pair(ctx, a, b)
        a_id, machine, grant_id = pairing
        sensitive.add(grant_id)
        ctx.require(_json(ctx, a, "GET", _proxy(machine, SELF))["id"] == machine,
                    "the paired HTTP proxy reaches B's identity")
        task = _history(ctx, b)
        url, _ = _ticket(ctx, a, machine, sensitive)
        _check_chat(ctx, a, url)
        _rejected_ticket(ctx, a, url, "reused")

        a.restart()
        b.restart()
        grants = _json(ctx, b, "GET", GRANTS)["grants"]
        ctx.require(_json(ctx, a, "GET", SELF)["id"] == a_id
                    and _json(ctx, b, "GET", SELF)["id"] == machine
                    and len(grants) == 1 and grants[0]["id"] == grant_id and grants[0]["ownerId"] == a_id
                    and _json(ctx, a, "GET", _proxy(machine, SELF))["id"] == machine,
                    "both machine identities and the same pairing survive a restart")
        url, _ = _ticket(ctx, a, machine, sensitive)
        _check_chat(ctx, a, url)
        _check_dispatch(ctx, a, b, machine, task)

    with ctx.case("machine-scope-revoke"):
        try:
            if pairing is None:
                ctx.block("the transport case could not establish a real machine pairing")
            _check_revoke(ctx, a, b, pairing[1], sensitive)
        finally:
            _check_redaction(ctx, a, b, sensitive)
