"""Exercise the gateway's CLI children through chat and the signed relay routes."""

import base64
from contextlib import contextmanager
import hashlib
from http import client, server
import json
import os
from pathlib import Path
import secrets
import sys
import threading
from urllib.parse import quote, urlsplit

from chat_scenarios import turn
from harness import HOST_ERRORS, RESPONSE_LIMIT
from wire import chat, mock_json, WebSocket, write_json


THREAD_EXEC = "th_exec_06"
THREAD_APP = "th_app_06"


def setup(ctx):
    directory = ctx.root / "cli-peers"
    directory.mkdir()
    source = (ctx.here / "fixtures" / "06-cli.py").read_bytes()
    ctx.event("fixture-source", path="fixtures/06-cli.py", sha256=hashlib.sha256(source).hexdigest())
    (directory / "gateway-path").write_text(str(Path(ctx.config["gateway"]).resolve()))
    programs = {}
    for cli in ("claude", "codex", "agy"):
        binary = directory / cli
        binary.write_bytes(("#!" + sys.executable + "\n").encode() + source)
        binary.chmod(0o700)
        programs["MULTICC_" + cli.upper() + "_BIN"] = str(binary)
    write_json(ctx.state / "sessions.json", [
        {"id": cli, "kind": "chat", "type": "gateway", "cwd": str(ctx.work), "cli": cli}
        for cli in ("claude", "codex", "codex-exp")
    ])
    ctx.gateway(env=programs)


def records(ctx, event, **fields):
    path = ctx.root / "cli-peers" / "cli-events.jsonl"
    if not path.is_file():
        return []
    rows = (json.loads(line) for line in path.read_text().splitlines())
    return [row for row in rows if row["event"] == event
            and all(row.get(k) == v for k, v in fields.items())]


def checkpoint(ctx, session):
    raw = json.loads((ctx.state / "sessions.json").read_text())
    rows = raw.get("data", []) if isinstance(raw, dict) else raw
    return next(row for row in rows if row["id"] == session).get("cliSessionId")


def alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def require_reaped(ctx, pid):
    ctx.wait(lambda: not alive(pid), "fixture child %d to exit" % pid)
    ctx.event("cli-child-exited", evidence=True, pid=pid)


def assert_history(ctx, ws, prompt):
    rows = ws.until("chat_history")["messages"]
    ctx.require(any(r.get("role") == "user" and r.get("content") == prompt for r in rows)
                and sum(r.get("role") == "assistant" and r.get("content") == prompt + " reply"
                        for r in rows) == 1, "the user message and one assistant reply survived restart")


def codex_success(ctx, ws, prompt):
    start, route = turn(ctx, ws, prompt)
    attempt = route["routeAttemptId"]
    answers, results, phases = [], [], []
    for _ in range(96):
        frame = ws.receive()
        kind = frame["type"]
        if kind in ("assistant", "result", "provider_route_event"):
            ctx.require(frame.get("routeAttemptId") == attempt, "output belongs to the selected attempt")
            if kind == "assistant":
                answers.extend(part["text"] for part in frame["message"]["content"] if part["type"] == "text")
            elif kind == "result":
                results.append(frame["usage"])
            else:
                phases.append(frame["routePhase"])
        if kind == "stream_end":
            break
        ctx.require(kind not in ("error", "__closed__"), "the Codex stream remained open until completion")
    else:
        raise AssertionError("missing Codex stream_end")
    ctx.require(route["turnId"] == start["turnId"] and phases == ["succeeded"],
                "the selected attempt succeeded and the stream ended")
    ctx.require(answers == [prompt + " reply"], "exactly one CLI reply reached the client")
    usage = {"input_tokens": 8, "cache_read_input_tokens": 3, "output_tokens": 4, "total_tokens": 15}
    ctx.require(len(results) == 1 and all(results[0].get(k) == v for k, v in usage.items()),
                "the gateway reported the provider's actual usage, counting cached input once")


def codex_failure(ctx, ws, prompt, error_fragment):
    _, route = turn(ctx, ws, prompt)
    error = ws.until("error")
    ctx.require(error["code"] == "chat_provider_error" and error_fragment in error["error"],
                "the failing provider protocol reached the chat client")
    final = ws.until("provider_route_event")
    ctx.require(final["routePhase"] == "failed" and final["routeAttemptId"] == route["routeAttemptId"],
                "the selected provider attempt failed")
    ws.until("stream_end")


def exec_protocol(ctx):
    with chat(ctx, "codex") as ws:
        ws.until("session_queue")
        codex_success(ctx, ws, "exec-first")
    ctx.require(checkpoint(ctx, "codex") == THREAD_EXEC, "exec saved its first thread ID")
    ctx.restart()
    with chat(ctx, "codex") as ws:
        assert_history(ctx, ws, "exec-first")
        ws.until("session_queue")
        codex_success(ctx, ws, "exec-resumed")
        codex_failure(ctx, ws, "exec-wrong-id", "different native thread")
    calls = records(ctx, "exec")
    ctx.require([(r["prompt"], r["resume"]) for r in calls] ==
                [("exec-first", None), ("exec-resumed", THREAD_EXEC), ("exec-wrong-id", THREAD_EXEC)],
                "exec read each prompt from stdin and resumed the saved thread")
    ctx.require(all(r["jsonFlag"] and r["skipRepo"] and r["stdinArg"] and
                    Path(r["cwd"]).resolve() == ctx.work.resolve() for r in calls),
                "each exec used the JSON protocol in the session workspace")
    ctx.require(checkpoint(ctx, "codex") == THREAD_EXEC, "a mismatched ID did not overwrite the checkpoint")


def app_protocol(ctx):
    with chat(ctx, "codex-exp") as ws:
        ws.until("session_queue")
        codex_success(ctx, ws, "app-first")
    ctx.require(checkpoint(ctx, "codex-exp") == THREAD_APP, "app-server saved its native thread")
    ctx.restart()
    with chat(ctx, "codex-exp") as ws:
        assert_history(ctx, ws, "app-first")
        ws.until("session_queue")
        codex_success(ctx, ws, "app-resumed")
        _, route = turn(ctx, ws, "app-hold")
        frame = ws.until("assistant")
        ctx.require(frame["message"]["content"][0]["text"] == "app-hold reply"
                    and frame["routeAttemptId"] == route["routeAttemptId"], "the held CLI turn emitted its delta")
        pid = records(ctx, "turn/start", prompt="app-hold")[-1]["pid"]
        ctx.require(alive(pid), "the app-server child was running before cancellation")
        ws.send({"type": "cancel", "operationId": "cancel-app-06"})
        released = ws.until("provider_route_event")
        ctx.require(released["routePhase"] == "released" and released["routeAttemptId"] == route["routeAttemptId"],
                    "cancellation released the selected attempt")
        ws.until("stream_end")
        require_reaped(ctx, pid)
        codex_success(ctx, ws, "app-after-cancel")
        turns = records(ctx, "turn/start")
        ctx.require([row["prompt"] for row in turns] == ["app-first", "app-resumed", "app-hold", "app-after-cancel"]
                    and all(row["thread"] == THREAD_APP for row in turns), "all four RPC turns used one thread")
        for i, row in enumerate(turns):
            method = "thread/start" if i == 0 else "thread/resume"
            opens = records(ctx, method, pid=row["pid"])
            ctx.require(len(opens) == 1 and Path(opens[0]["cwd"]).resolve() == ctx.work.resolve()
                        and Path(opens[0]["requestedCwd"]).resolve() == ctx.work.resolve()
                        and (i == 0 or (opens[0]["requestedThread"] == THREAD_APP and
                                        opens[0]["excludeTurns"] is True)),
                        "app-server opened the correct thread and working directory for " + row["prompt"])
        switch = ctx.root / "cli-peers" / "old-version"
        switch.touch()
        try:
            codex_failure(ctx, ws, "app-old-version", "unsupported app-server version")
        finally:
            switch.unlink()
    old = records(ctx, "initialize", version="0.153.9")
    ctx.require(len(old) == 1 and not any(records(ctx, name, pid=old[0]["pid"])
                for name in ("thread/start", "thread/resume", "turn/start")),
                "the gateway rejected the old app-server before opening a thread")
    ctx.require(checkpoint(ctx, "codex-exp") == THREAD_APP, "version rejection preserved the thread")


def claude_lifecycle(ctx):
    ctx.restart()
    with chat(ctx, "claude") as ws:
        ws.until("session_queue")
        turn(ctx, ws, "second", expected="reply:second")
        launches = records(ctx, "claude-chat")
        ctx.require(launches[-1]["resume"] and launches[0]["thread"] and
                    launches[-1]["thread"] == launches[0]["thread"], "Claude resumed the recorded CLI session")
        _, route = turn(ctx, ws, "hold")
        ws.until("stream_event")
        ws.send({"type": "cancel", "operationId": "stop-held"})
        event = ws.until("provider_route_event")
        ctx.require(event["routePhase"] == "released" and event["routeAttemptId"] == route["routeAttemptId"],
                    "Claude cancellation released the active attempt")
        ws.until("stream_end")
    ctx.require(records(ctx, "control", subtype="interrupt"), "cancel reached the Claude child")
    ctx.restart()
    with chat(ctx, "claude") as ws:
        rows = ws.until("chat_history")["messages"]
        ctx.require(any(r.get("cancelled") and r.get("partial") and r.get("content") == "partial-held"
                        for r in rows), "interrupted transcript survived gateway restart")


def check_backend(ctx, where, status, raw):
    if status == 503:
        try:
            body = json.loads(raw)
        except ValueError:
            body = {}
        code = body.get("code") if isinstance(body, dict) else None
        if isinstance(code, str) and code in HOST_ERRORS:
            ctx.block(f"{where} returned 503 {code}")


def management(ctx, method, path, body=None):
    # The share creation response contains a bearer credential. Capture status only.
    conn = client.HTTPConnection("127.0.0.1", ctx.port, timeout=10)
    try:
        conn.request(method, path, body=json.dumps(body) if body is not None else None,
                     headers={"X-Access-Token": ctx.token, "Content-Type": "application/json"})
        response = conn.getresponse()
        raw = response.read(RESPONSE_LIMIT + 1)
        ctx.event("relay-management", evidence=True, method=method, path=path, status=response.status)
        check_backend(ctx, path, response.status, raw)
        ctx.require(response.status == 200 and len(raw) <= RESPONSE_LIMIT,
                    f"{method} {path} returned {response.status}")
        return json.loads(raw)
    finally:
        conn.close()


class RelayFrames(WebSocket):
    """Reuse the RFC 6455 frame implementation with metadata-only evidence."""

    def __init__(self, ctx, sock, reader, label):
        self.target = ctx
        self.ctx = self  # WebSocket emits frame evidence through ctx.event.
        self.socket = sock
        self.reader = reader
        self.label = label

    def event(self, kind, *, evidence=False, **fields):
        body = fields.get("body")
        self.target.event(kind, evidence=evidence, protocol=self.label,
                          frameType=body.get("type") if isinstance(body, dict) else None)


@contextmanager
def relay_socket(ctx, path, token, *, reject=False):
    key = base64.b64encode(os.urandom(16)).decode()
    conn = client.HTTPConnection("127.0.0.1", ctx.port, timeout=10)
    try:
        conn.request("GET", path, headers={
            "Upgrade": "websocket", "Connection": "Upgrade", "Sec-WebSocket-Key": key,
            "Sec-WebSocket-Version": "13", "Authorization": "Bearer " + token,
        })
        # Keep the buffered reader that parsed the upgrade; it may already hold the first frame.
        with client.HTTPResponse(conn.sock) as response:
            response.begin()
            status = response.status
            ctx.event("relay-upgrade", evidence=True, path=path, status=status)
            if status != 101:
                check_backend(ctx, path, status, response.read(8192))
            if reject:
                location = urlsplit(response.getheader("Location", ""))
                login = status == 302 and not location.netloc and location.path == "/login"
                ctx.require(status in (401, 403) or login, f"scoped relay denied upgrade (HTTP {status})")
                yield None
            else:
                accept = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
                ctx.require(status == 101 and response.getheader("Sec-WebSocket-Accept") ==
                            base64.b64encode(accept).decode(), f"authorized relay upgraded (HTTP {status})")
                yield RelayFrames(ctx, conn.sock, response.fp, path)
    finally:
        conn.close()


def relay_target(ctx, family, name, upstream):
    if family == "agy":
        target = management(ctx, "POST", "/api/agy/accounts", {"label": name})["created"]["id"]
        base = "/api/agy/accounts/" + quote(target, safe="")
        path = "/agy-proxy/" + quote(target, safe="") + "/turn"
    else:
        result = management(ctx, "POST", "/api/providers", {
            "appType": family, "name": name, "baseUrl": upstream, "model": "fixture-06",
            "models": ["fixture-06"], "authToken": "fixture-only-06",
            "apiFormat": "anthropic" if family == "claude" else "openai_responses",
        })
        target = quote(result["id"], safe="")
        base = f"/api/providers/{family}/{target}"
        suffix = "/remote/cli-turn" if family == "claude" else "/cli-turn"
        path = f"/{family}-proxy/{target}" + suffix
    return base, path


def issue_share(ctx, base):
    result = management(ctx, "POST", base + "/relay-share",
                        {"mode": "cli", "publicBaseUrl": f"http://127.0.0.1:{ctx.port}",
                         "token": secrets.token_urlsafe(24)})
    prefix, encoded = result["code"].split(".", 1)
    ctx.require(prefix == "mcrelay1", "the real share API issued a relay code")
    payload = json.loads(base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)))
    ctx.require(payload["mode"] == "cli" and payload["relayShareId"] == result["share"]["id"]
                and bool(payload.get("authToken")), "the issued CLI credential belongs to the stored share")
    return result["share"]["id"], payload["authToken"]


def relay_turn(ctx, ws, family, prompt):
    frame = {"type": "start", "prompt": prompt, "localRoot": str(ctx.work), "localOs": sys.platform}
    if family == "claude":
        frame.update(sessionId="5ef3bcb0-63b4-42fb-9d79-80d536c2f106", resume=prompt.endswith("-hold"))
    elif family == "codex":
        frame["threadId"] = "th_relay_06"
    else:
        frame["agyArgs"] = ["--output-format", "stream-json"]
    ws.send(frame)
    holding = prompt.endswith("-hold")
    event_type = "agy_event" if family == "agy" else "cli_event"
    observed_output = terminal = False
    for _ in range(64):
        packet = ws.receive()
        if packet["type"] == "exit":
            ctx.require(not holding and observed_output and terminal and packet["code"] == 0,
                        family + " emitted its reply, successful terminal event and exit 0")
            return
        ctx.require(packet["type"] != "__closed__", family + " remained connected for the CLI result")
        if packet["type"] != event_type:
            continue
        line = json.loads(packet["line"])
        if family == "claude":
            if line.get("type") == "assistant":
                observed_output = line["message"]["content"][0]["text"] == prompt + " reply"
            if line.get("type") == "result":
                terminal = (line.get("subtype") == "success" and line.get("is_error") is False
                            and line.get("result") == prompt + " reply")
        elif family == "codex":
            if line.get("method") == "item/agentMessage/delta":
                observed_output = line["params"].get("delta") == prompt + " reply"
            if line.get("method") == "turn/completed":
                terminal = (line["params"].get("threadId") == frame["threadId"]
                            and line["params"]["turn"].get("status") == "completed")
        else:
            if line.get("event") == "message":
                observed_output = line.get("text") == prompt + " reply"
            if line.get("event") == "result":
                terminal = (line["result"].get("status") == "SUCCESS"
                            and line["result"].get("conversation_id") == "agy-fixture-06")
        if holding and observed_output:
            return
    raise AssertionError(f"{family} relay did not complete the requested protocol")


def relay_protocol(ctx, family, upstream):
    base, path = relay_target(ctx, family, "06-" + family, upstream)
    other_base, other = relay_target(ctx, family, "06-other-" + family, upstream)
    ctx.require(path != other, "the isolation probe addresses a second real target")
    share, token = issue_share(ctx, base)
    _, other_token = issue_share(ctx, other_base)
    with relay_socket(ctx, other, other_token):
        pass
    launch_event = "turn/start" if family == "codex" else "relay"
    calls = []
    for prompt in ("relay-06-normal", "relay-06-hold"):
        with relay_socket(ctx, path, token) as ws:
            relay_turn(ctx, ws, family, prompt)
            matches = records(ctx, launch_event, cli=family, prompt=prompt)
            ctx.require(len(matches) == 1, family + " ran the fixture child for this prompt")
            calls.append(matches[0])
            if prompt.endswith("-hold"):
                ctx.require(alive(matches[0]["pid"]), family + " had a live child before disconnect")
        require_reaped(ctx, matches[0]["pid"])
    if family == "claude":
        ctx.require(all(c["strict"] and c["settingSources"] == "" for c in calls)
                    and calls[0]["session"] and calls[0]["session"] == calls[1]["session"]
                    and calls[0]["cwd"] == calls[1]["cwd"], "Claude resumed in the same restricted relay workspace")
    elif family == "codex":
        for call in calls:
            opens = records(ctx, "thread/resume", pid=call["pid"])
            ctx.require(len(opens) == 1 and opens[0]["requestedThread"] == "th_relay_06"
                        and opens[0]["sandbox"] == "read-only" and opens[0]["approval"] == "untrusted",
                        "Codex relay resumed the scoped thread with read-only sandbox and untrusted approval")
    before = len(records(ctx, "launch", cli=family))
    with relay_socket(ctx, other, token, reject=True):
        pass
    ctx.require(len(records(ctx, "launch", cli=family)) == before, "cross-target rejection launched no child")
    result = management(ctx, "DELETE", "/api/provider-relay-shares/" + quote(share, safe=""))
    ctx.require(result.get("ok") is True, "the management API revoked the active share")
    ctx.restart()
    # Control for auth and the new ephemeral port after restart.
    with relay_socket(ctx, other, other_token):
        pass
    before = len(records(ctx, "launch", cli=family))
    with relay_socket(ctx, path, token, reject=True):
        pass
    ctx.require(len(records(ctx, "launch", cli=family)) == before,
                "the revoked share still cannot launch a relay child after restart")


def router_reply(ctx, text):
    if text.startswith("blocked: "):
        ctx.block(text)
    inventory = json.loads(text)
    ctx.require(inventory.get("machines") == [] and inventory.get("self", {}).get("local") is True
                and bool(inventory["self"].get("id")), "the live tool read the isolated machine inventory")
    return inventory


def router_protocol(ctx, upstream):
    base, path = relay_target(ctx, "claude", "06-router", upstream)
    _, token = issue_share(ctx, base)
    peer_dir = ctx.root / "cli-peers"
    with relay_socket(ctx, path, token) as relay, chat(ctx, "claude") as local:
        local.until("session_queue")
        start, route = turn(ctx, local, "router-client-06")
        local.until("stream_event")
        local_done = False
        try:
            relay.send({"type": "start", "prompt": "relay-06-router", "localRoot": str(ctx.work),
                        "localOs": sys.platform, "routerContext": {
                            "enabled": True, "sessionId": "claude", "turnId": start["turnId"]}})
            inventory = None
            for _ in range(32):
                frame = relay.receive()
                if frame["type"] == "router_tool_req":
                    ctx.require(inventory is None and frame.get("tool") == "list_machines" and
                                frame["body"].get("arguments") == {} and frame.get("reqId"),
                                "the native relay forwarded the read-only MCP call")
                    (peer_dir / "router-request").touch()
                    answer = local.until("assistant")
                    ctx.require(answer["routeAttemptId"] == route["routeAttemptId"],
                                "the borrowing chat turn ran the tool with its live capability")
                    done = local.until("provider_route_event")
                    local.until("stream_end")
                    local_done = True
                    ctx.require(done["routePhase"] == "succeeded", "the borrowing turn completed")
                    inventory = router_reply(ctx, answer["message"]["content"][0]["text"])
                    relay.send({"type": "router_tool_res", "reqId": frame["reqId"], "status": 200,
                                "body": {"result": inventory}})
                elif frame["type"] == "cli_event":
                    event = json.loads(frame["line"])
                    if event.get("type") == "result":
                        returned = router_reply(ctx, event.get("result", ""))
                        ctx.require(inventory == returned and event.get("is_error") is False,
                                    "the hosting CLI received the reply through its native MCP child")
                        ctx.require(relay.until("exit")["code"] == 0, "the relay exited successfully")
                        return
                elif frame["type"] in ("exit", "__closed__"):
                    raise AssertionError("relay closed before returning the Router tool result")
            raise AssertionError("relay did not deliver the MCP tool result")
        finally:
            if not local_done:
                (peer_dir / "router-abort").touch()
                local.send({"type": "cancel", "operationId": "end-router-fixture"})


@contextmanager
def model_upstream():
    # The standard HTTP fixture records every header. Keep provider credentials out of evidence.
    class Models(server.BaseHTTPRequestHandler):
        def do_GET(self):
            mock_json(self, {"data": [{"id": "fixture-06"}]})

        def log_message(self, *_):
            pass

    with server.ThreadingHTTPServer(("127.0.0.1", 0), Models) as listener:
        thread = threading.Thread(target=listener.serve_forever, daemon=True)
        thread.start()
        try:
            yield f"http://127.0.0.1:{listener.server_port}"
        finally:
            listener.shutdown()
            thread.join()


def run(ctx):
    setup(ctx)
    with ctx.case("cli-launch-protocol"):
        with chat(ctx, "claude") as ws:
            ws.until("session_queue")
            turn(ctx, ws, "first", expected="reply:first")
        ctx.require(records(ctx, "claude-chat", streamInput=True, resume=False)
                    and records(ctx, "control", subtype="initialize"), "Claude started and initialized stream-json")
    with ctx.case("cli-lifecycle"):
        claude_lifecycle(ctx)
    with ctx.case("codex-exec-protocol"):
        exec_protocol(ctx)
    with ctx.case("codex-app-server-protocol"):
        app_protocol(ctx)

    with model_upstream() as upstream:
        for family in ("claude", "codex", "agy"):
            with ctx.case(f"{family} signed CLI relay", covers=("native-cli-relay",)):
                relay_protocol(ctx, family, upstream)
        with ctx.case("turn-scoped native Router MCP over CLI relay", covers=("native-cli-relay",)):
            router_protocol(ctx, upstream)
