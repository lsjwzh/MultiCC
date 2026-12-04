import json
import socket
from urllib.parse import urlencode

from chat_scenarios import prepare, turn
from wire import WebSocket, chat, json_response


TURN_FRAMES = {
    "assistant", "chat_history", "chat_msg_meta", "error", "provider_route_event",
    "stream_end", "stream_event", "stream_start",
}
PRESSURE_SESSION = "pressure"
PRESSURE_PROMPT = "acceptance pressure"
PRESSURE_BATCHES = 6
PRESSURE_FRAMES_PER_BATCH = 16
PRESSURE_FRAME_BYTES = 128 * 1024


def subscribe(ctx, connection, session, *, streaming=False):
    initial = connection.until("system", predicate=lambda frame: frame.get("subtype") == "init")
    ctx.require(initial.get("session_id") == session and initial.get("is_streaming") is streaming,
                f"{session} subscription reports its own {'streaming' if streaming else 'idle'} state")
    return initial


def through(ctx, connection, kind):
    frames = []
    for _ in range(96):
        frame = connection.receive()
        if frame.get("type") == kind:
            return frames
        ctx.require(frame.get("type") != "__closed__", f"socket remains open through {kind}")
        frames.append(frame)
    raise AssertionError(f"WebSocket did not deliver {kind!r}")


def quiet_through_pong(ctx, connection, detail):
    # A pong traverses the same live send queue as previously published frames.
    connection.send({"type": "ping"})
    frames = through(ctx, connection, "pong")
    ctx.require(not TURN_FRAMES.intersection(frame.get("type") for frame in frames), detail)


def history(ctx):
    with chat(ctx) as connection:
        subscribe(ctx, connection, "native")
        page = connection.until("chat_history")
        connection.until("session_queue")
    return [(row["id"], row["role"], row["content"], row.get("turnId")) for row in page["messages"]]


def install_pressure_fixture(ctx, fixture):
    if fixture is None or not fixture.is_file():
        ctx.block("the isolated Claude protocol fixture was not prepared")

    source = fixture.read_text(encoding="utf-8")
    dispatch = '\n    case "$line" in\n'
    if source.count(dispatch) != 1:
        ctx.block("the shared Claude fixture no longer has the expected prompt dispatch")

    directory = ctx.home / "acceptance-05-pressure"
    directory.mkdir()
    payload = "x" * PRESSURE_FRAME_BYTES
    for batch in range(PRESSURE_BATCHES):
        with (directory / f"batch-{batch}.jsonl").open("w", encoding="utf-8") as output:
            for index in range(batch * PRESSURE_FRAMES_PER_BATCH,
                               (batch + 1) * PRESSURE_FRAMES_PER_BATCH):
                # Thinking deltas travel through the WS send queue without
                # adding the pressure payload to the assistant transcript.
                output.write(json.dumps({"type": "stream_event", "event": {
                    "type": "content_block_delta", "index": index,
                    "delta": {"type": "thinking_delta", "thinking": payload},
                }}) + "\n")

    batches = " ".join(map(str, range(PRESSURE_BATCHES)))
    assistant = json.dumps({"type": "assistant", "message": {"content": [
        {"type": "text", "text": "fixture pressure complete"},
    ]}})
    result = json.dumps({"type": "result", "subtype": "success", "is_error": False, "usage": {}})
    branch = f"""        *'"type":"user"'*'"text":"{PRESSURE_PROMPT}"'*)
            pressure="$HOME/{directory.name}"
            for batch in {batches}; do
                while [ ! -f "$pressure/release-$batch" ]; do
                    [ ! -f "$pressure/abort" ] || exit 1
                    sleep 0.01
                done
                cat "$pressure/batch-$batch.jsonl" || exit 1
            done
            while [ ! -f "$pressure/finish" ]; do
                [ ! -f "$pressure/abort" ] || exit 1
                sleep 0.01
            done
            printf '%s\\n' '{assistant}' '{result}'
            ;;
"""
    prepared = fixture.with_name(f"{fixture.name}-pressure")
    prepared.write_text(source.replace(dispatch, dispatch + branch, 1), encoding="utf-8")
    prepared.chmod(0o700)
    prepared.replace(fixture)
    return directory


def slow_subscriber(ctx, fixture):
    directory = install_pressure_fixture(ctx, fixture)
    path = "/ws/chat?" + urlencode({"session": PRESSURE_SESSION})
    headers = {"X-Access-Token": ctx.token}
    try:
        slow_socket = WebSocket(ctx, path, headers=headers, label="chat-05-slow")
        with slow_socket as slow, WebSocket(ctx, path, headers=headers, label="chat-05-healthy") as healthy:
            try:
                slow.socket.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 4096)
            except OSError as error:
                ctx.block(f"cannot constrain the slow TCP subscriber receive window: {error}")
            receive_buffer = slow.socket.getsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF)
            subscribe(ctx, slow, PRESSURE_SESSION)
            slow.until("session_queue")
            subscribe(ctx, healthy, PRESSURE_SESSION)
            healthy.until("session_queue")
            start, route = turn(ctx, healthy, PRESSURE_PROMPT, ident="acceptance-05-pressure")

            # Leave slow unread. Release one batch at a time after the healthy
            # client has drained the previous batch, below its send limit.
            for batch in range(PRESSURE_BATCHES):
                (directory / f"release-{batch}").touch()
                for offset in range(PRESSURE_FRAMES_PER_BATCH):
                    index = batch * PRESSURE_FRAMES_PER_BATCH + offset
                    frame = healthy.until("stream_event")
                    event = frame["event"]
                    ctx.require(event["index"] == index
                                and len(event["delta"]["thinking"]) == PRESSURE_FRAME_BYTES
                                and frame["turnId"] == start["turnId"],
                                f"healthy subscriber receives pressure event {index} in order")
            frames = PRESSURE_BATCHES * PRESSURE_FRAMES_PER_BATCH
            ctx.event("ws-pressure-delivered", evidence=True, frames=frames,
                      payloadBytes=frames * PRESSURE_FRAME_BYTES, slowReceiveBuffer=receive_buffer)

            # Drain the already-written bytes using the same buffered reader,
            # allowing the server to flush the real close frame.
            slow.socket.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1024 * 1024)
            closed = slow.until("__closed__", limit=frames + 16)
            ctx.require(closed["code"] == 1013, "the slow subscriber receives a backpressure close")

            (directory / "finish").touch()
            answer = healthy.until("assistant")
            ctx.require(answer["routeAttemptId"] == route["routeAttemptId"]
                        and answer["message"]["content"][0]["text"] == "fixture pressure complete",
                        "the healthy subscriber still receives output after the other socket closes")
            result = healthy.until(
                "provider_route_event", predicate=lambda event: event.get("routePhase") == "succeeded"
            )
            ctx.require(result["turnId"] == start["turnId"], "the same turn completes under backpressure")
            healthy.until("stream_end")
    finally:
        (directory / "abort").touch()


def run(ctx) -> None:
    fixture = None
    with ctx.case("chat-connect-resume"):
        fixture = prepare(ctx, sessions=("native", "other", PRESSURE_SESSION))
        with chat(ctx) as origin:
            subscribe(ctx, origin, "native")
            origin.until("session_queue")
            start, _ = turn(ctx, origin, "first", ident="acceptance-05-first", expected="fixture first")
        rows = history(ctx)
        ctx.require([(role, content, turn_id) for _, role, content, turn_id in rows] == [
            ("user", "first", start["turnId"]), ("assistant", "fixture first", start["turnId"]),
        ], "reconnect restores the committed user/assistant pair for the original turn")
        ctx.require(len({ident for ident, *_ in rows}) == 2 and all(row[0] for row in rows),
                    "the recovered messages retain distinct durable IDs")
        ctx.restart()
        ctx.require(history(ctx) == rows,
                    "a fresh gateway restores both messages, including their original IDs and turn")

    with ctx.case("chat broadcast, live reconnect and session isolation",
                  covers=("chat-backpressure-broadcast",)):
        with chat(ctx) as observer, chat(ctx, "other") as isolated:
            subscribe(ctx, observer, "native")
            observer.until("session_queue")
            subscribe(ctx, isolated, "other")
            isolated.until("session_queue")
            with chat(ctx) as origin:
                origin.until("session_queue")
                start, route = turn(ctx, origin, "hold", ident="acceptance-05-hold")
                observed_start = observer.until("stream_start")
                delta = observer.until("stream_event")
                ctx.require(observed_start["turnId"] == start["turnId"],
                            "simultaneous subscribers see the same active turn")
                ctx.require(delta["turnId"] == start["turnId"]
                            and delta["routeAttemptId"] == route["routeAttemptId"]
                            and delta["event"]["delta"]["text"] == "fixture holding",
                            "the observer receives the route-correlated output of the originating socket")
            quiet_through_pong(ctx, isolated, "another session does not receive the held turn or its output")
            with chat(ctx) as resumed:
                initial = subscribe(ctx, resumed, "native", streaming=True)
                frames = through(ctx, resumed, "session_queue")
                pages = [frame for frame in frames if frame.get("type") == "chat_history"]
                ctx.require(initial["turnId"] == start["turnId"] and len(pages) == 1,
                            "a new socket joins the same turn after the originating socket disconnects")
                live = [row for row in pages[0]["messages"] if row.get("streaming") is True]
                ctx.require(len(live) == 1 and live[0]["role"] == "assistant"
                            and live[0]["content"] == "fixture holding"
                            and all(frame.get("type") != "stream_event" for frame in frames),
                            "replay delivers one live assistant snapshot with no duplicated delta")
                turn(ctx, isolated, "independent", ident="acceptance-05-other", expected="fixture first")
                quiet_through_pong(ctx, observer,
                                   "the first session remains connected without receiving the second turn")
                resumed.send({"type": "cancel", "operationId": "acceptance-05-cancel"})
                for subscriber in (resumed, observer):
                    released = subscriber.until(
                        "provider_route_event", predicate=lambda event: event.get("routePhase") == "released"
                    )
                    ctx.require(released["turnId"] == start["turnId"]
                                and released["routeAttemptId"] == route["routeAttemptId"],
                                "both subscribers see the same original turn released after reconnect")
                    subscriber.until("stream_end")
        with chat(ctx) as idle:
            subscribe(ctx, idle, "native")
            idle.until("session_queue")

    with ctx.case("reject a share replayed on another session", covers=("chat-backpressure-broadcast",)):
        share = json_response(ctx, "POST", "/api/sessions/native/share", {"access": "view"})
        token = share.get("token")
        ctx.require(isinstance(token, str) and bool(token), "the gateway issued a scoped view share")
        remote = {"X-Forwarded-Proto": "https"}
        allowed = "/ws/chat?" + urlencode({"session": "native", "share": token})
        forbidden = "/ws/chat?" + urlencode({"session": "other", "share": token})
        with WebSocket(ctx, allowed, headers=remote) as viewer:
            subscribe(ctx, viewer, "native")
            viewer.until("session_queue")
            viewer.send({"type": "user_message", "text": "forbidden input", "clientMsgId": "share-write"})
            quiet_through_pong(ctx, viewer, "view-only authorization cannot submit a chat turn")
        with WebSocket(ctx, forbidden, headers=remote) as rejected:
            first = rejected.receive()
            ctx.require(first.get("type") == "__closed__" and first.get("code") == 4003,
                        "a share for another session closes before publishing any session state")
        ctx.require(all(row[2] != "forbidden input" for row in history(ctx)),
                    "the view-only submission was not added to the durable transcript")
        with chat(ctx, "other") as member:
            subscribe(ctx, member, "other")
            page = member.until("chat_history")
            ctx.require([row["content"] for row in page["messages"]] == ["independent", "fixture first"],
                        "the denied connection leaves the other session's history intact")

    with ctx.case("chat-slow-subscriber"):
        slow_subscriber(ctx, fixture)

    with ctx.case("aux upgrade and history", covers=("chat-connect-resume",)):
        with WebSocket(ctx, "/ws/aux", headers={"X-Access-Token": ctx.token}) as aux:
            ctx.require(isinstance(aux.until("aux_init")["status"], dict),
                        "the native Aux socket returned its initial status")
            ctx.require(isinstance(aux.until("aux_history")["messages"], list),
                        "the native Aux socket returned history")

    with ctx.case("history clear and reconnect", covers=("chat-connect-resume",)):
        previous = history(ctx)
        ctx.require(bool(previous), "the chat has visible history before clearing")
        with chat(ctx) as requester, chat(ctx) as observer:
            for connection in (requester, observer):
                subscribe(ctx, connection, "native")
                connection.until("session_queue")
            requester.send({"type": "clear_history"})
            for connection in (requester, observer):
                reset = connection.until("chat_history_reset")
                ctx.require(reset["displayOnly"] is True and reset["messages"] == []
                            and reset["removedCount"] == len(previous),
                            "clearing history updates both live views")
        ctx.restart()
        with chat(ctx) as reconnected:
            subscribe(ctx, reconnected, "native")
            frames = through(ctx, reconnected, "session_queue")
            ctx.require(all(frame.get("messages") == [] for frame in frames
                            if frame.get("type") == "chat_history"),
                        "a fresh gateway keeps cleared messages out of reconnect history")
