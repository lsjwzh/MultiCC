"""Claude CLI fixture exercising MultiCC's real line protocol and MCP bridge."""

from pathlib import Path

from wire import chat, write_json


def prepare(ctx, *, sessions=("native",), fixture="claude", extra_sessions=()):
    fixture = ctx.here / "fixtures" / fixture
    binary = ctx.root / "claude-fixture"
    binary.write_bytes(fixture.read_bytes())
    binary.chmod(0o700)
    write_json(ctx.state / "sessions.json", [
        {"id": ident, "kind": "chat", "type": "gateway", "cwd": str(ctx.work), "cli": "claude"}
        for ident in sessions
    ] + list(extra_sessions))
    ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(binary)})
    return binary


def turn(ctx, connection, prompt, *, ident=None, expected=None, task_shell=False):
    ident = ident or prompt
    payload = {"type": "user_message", "text": prompt, "clientMsgId": ident}
    if task_shell:
        payload["taskShell"] = True
    connection.send(payload)
    routed = connection.until("task_shell_routed") if task_shell else None
    if routed is not None:
        ctx.require(routed.get("ok") is True and routed.get("clientMsgId") == ident
                    and bool(routed.get("receiptId")),
                    f"task shell accepted the submitted prompt {ident}")
    meta = connection.until("chat_msg_meta")
    start = connection.until("stream_start")
    route = connection.until("provider_route_event")
    expected_client_id = routed["receiptId"] if routed is not None else ident
    ctx.require(meta["clientMsgId"] == expected_client_id and meta["message"]["content"] == prompt,
                f"acknowledged exactly the submitted prompt {ident}")
    ctx.require(start["turnId"] == meta["message"]["turnId"] == route["turnId"]
                and route["routePhase"] == "selected" and bool(route["routeAttemptId"]),
                "admission, stream and provider share the actual turn and route attempt")
    if expected is not None:
        answer = connection.until("assistant")
        ctx.require(answer["message"]["content"][0]["text"] == expected
                    and answer["routeAttemptId"] == route["routeAttemptId"],
                    "the streamed assistant output came from the fixture child")
        done = connection.until("provider_route_event")
        ctx.require(done["routePhase"] == "succeeded", "provider attempt completed successfully")
        connection.until("stream_end")
    return start, route


def finish_cancel(ctx, connection, marker, *, task_shell=False, turn_id=None):
    payload = {"type": "cancel", "operationId": marker}
    if task_shell:
        payload["taskShell"] = True
        payload["clientMsgId"] = marker
        payload["turnId"] = turn_id
    connection.send(payload)
    if task_shell:
        routed = connection.until("task_shell_routed")
        ctx.require(routed.get("decision") == "cancel" and routed.get("clientMsgId") == marker,
                    "task shell accepted the cancellation")
    event = connection.until("provider_route_event")
    ctx.require(event["routePhase"] == "released", "cancel released the active attempt")
    connection.until("stream_end")
    path = ctx.home / "interrupted"
    ctx.require(path.is_file() and "cancelled" in path.read_text(),
                "the local CLI process received the interrupt control frame")


def read_marker(ctx, path):
    path = Path(path)
    output = path.read_text(encoding="utf-8") if path.is_file() else None
    ctx.event("fixture-marker", path=str(path), output=output)
    return output
