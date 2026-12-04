"""Exercise the Rust chat owner against an isolated Claude stream-json peer."""
import base64
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import struct
import sys
import time
from urllib.parse import quote


def setup(ctx, *, peer=None, sessions=("native",)):
    if not ctx.current_gateway:
        binary = ctx.root / "external-claude"
        binary.write_text("#!" + sys.executable + "\n" + (peer or PEER))
        binary.chmod(0o700)
        # Import an existing ordinary chat, as in native/gateway/tests/ws_chat.rs.
        (ctx.state / "sessions.json").write_text(json.dumps([
            {"id": session, "kind": "chat", "type": "gateway", "cwd": str(ctx.work), "cli": "claude"}
            for session in sessions
        ]))
        ctx.gateway(env={"MULTICC_CLAUDE_BIN": str(binary)})


PEER = r'''
import json, os, sys
from pathlib import Path
from urllib.request import Request, urlopen
def emit(**event):
    print(json.dumps(event), flush=True)
def record(value):
    with (Path(os.environ["HOME"]) / "provider-events").open("a") as log:
        print(json.dumps(value), file=log)
record({"pid": os.getpid(), "argv": sys.argv[1:]})
for line in sys.stdin:
    frame = json.loads(line)
    if frame.get("type") == "control_request":
        record({"control": frame["request"]["subtype"]})
        emit(type="control_response", response={"subtype":"success","request_id":frame["request_id"],"response":{}})
    elif frame.get("type") == "user":
        content = frame["message"]["content"]
        prompt = content if isinstance(content, str) else next(p["text"] for p in content if p.get("type") == "text")
        record({"prompt": prompt})
        if prompt == "gate":
            import time
            release = Path(os.environ["HOME"]) / "release-provider"
            deadline = time.monotonic() + 15
            while not release.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
        if prompt == "hold":
            emit(type="stream_event", event={"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial-held"}})
            continue
        if prompt == "ask":
            config = json.loads(sys.argv[sys.argv.index("--mcp-config")+1])
            endpoint = config["mcpServers"]["multicc_questions"]
            call = {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"wait_for_user_answer","arguments":{"question":"Which workspace?","options":["local","remote"]}}}
            req = Request(endpoint["url"], data=json.dumps(call).encode(), headers={**endpoint["headers"],"Content-Type":"application/json"})
            with urlopen(req, timeout=5) as response:
                if b"waiting_reply_signal_recorded" not in response.read():
                    raise ValueError("question tool rejected")
        answer = "reply:" + prompt
        emit(type="assistant", message={"content":[{"type":"text","text":answer}]})
        emit(type="result", subtype="success", is_error=False, result=answer, usage={"input_tokens":11,"output_tokens":3})
'''


class Chat:
    def __init__(self, ctx, sock, stream):
        self.ctx, self.sock, self.stream = ctx, sock, stream

    def send(self, **frame):
        raw = json.dumps(frame).encode()
        key = os.urandom(4)
        size = len(raw)
        prefix = bytes([0x81, 0x80 | min(size, 126)])
        if size >= 126:
            prefix += struct.pack(">H", size)
        self.sock.sendall(prefix + key + bytes(v ^ key[i % 4] for i, v in enumerate(raw)))

    def until(self, kind, *, reject=(), observe=None):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            header = self.stream.read(2)
            if len(header) != 2 or header[0] & 15 == 8:
                raise EOFError("chat closed before " + kind)
            size = header[1] & 127
            if size == 126:
                size = struct.unpack(">H", self.stream.read(2))[0]
            elif size == 127:
                size = struct.unpack(">Q", self.stream.read(8))[0]
            if size > 8 * 1024 * 1024:
                raise ValueError("oversized frame")
            raw = self.stream.read(size)
            if header[0] & 15 == 1:
                event = json.loads(raw)
                self.ctx.event("chat-frame", evidence=True, payload=event)
                if observe is not None:
                    observe(event)
                if event.get("type") in reject:
                    raise AssertionError(
                        f"waiting for {kind}: gateway returned {event['type']} "
                        f"{event.get('code', '')} {event.get('error', '')}"
                    )
                if event.get("type") == kind:
                    return event
        raise TimeoutError(kind)


@contextmanager
def chat(ctx, session="native"):
    key = base64.b64encode(os.urandom(16)).decode()
    with socket.create_connection(("127.0.0.1", ctx.port), timeout=12) as sock, sock.makefile("rb") as stream:
        sock.sendall((f"GET /ws/chat?session={quote(session, safe='')} HTTP/1.1\r\nHost: localhost:{ctx.port}\r\n"
                      f"Authorization: Bearer {ctx.token}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                      f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n").encode())
        ctx.require(stream.readline().split()[1] == b"101", "chat websocket upgrade")
        while True:
            line = stream.readline()
            if not line or line == b"\r\n":
                break
        yield Chat(ctx, sock, stream)


def turn(ws, prompt):
    ws.send(type="user_message", text=prompt, clientMsgId=prompt)
    result = ws.until("assistant")
    ws.until("stream_end")
    return result["message"]["content"][0]["text"]


def api(ctx, method, path, body=None, status=200):
    r = ctx.http(method, path, body)
    ctx.require(r.status == status, f"{method} {path}: {r.status}, expected {status}")
    return r.json()


def make_shell(ctx, label):
    setup(ctx)
    repo = ctx.work / label
    repo.mkdir()
    ctx.command(label + "-init", ["git", "init", "-q"], cwd=repo)
    ctx.command(label + "-commit", ["git", "commit", "--allow-empty", "-qm", "fixture"], cwd=repo)
    directory = api(ctx, "POST", "/api/directories", {"name": label, "path": str(repo)})
    session = api(ctx, "POST", f"/api/directories/{directory['id']}/sessions", {"kind":"chat","cli":"claude","label":label})
    shell = api(ctx, "POST", "/api/task-shells", {"sessionId":session["id"]})
    return "/api/task-shells/" + shell["id"], session["id"], shell["currentTaskId"]
