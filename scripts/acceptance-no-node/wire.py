"""Loopback WebSocket and JSON helpers for the product and desktop protocols."""

import base64
import hashlib
import json
import os
from pathlib import Path
import socket
import struct
from urllib.parse import quote, urlsplit

from harness import HOST_ERRORS, RESPONSE_LIMIT


def json_response(ctx, method, path, body=None, *, status=200, **kwargs):
    response = ctx.http(method, path, body, **kwargs)
    ctx.require(response.status == status, f"{method} {path} status is {status}: {response.text[:600]}")
    return response.json()


def write_json(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False) + "\n", encoding="utf-8")


def mock_json(request, value, status=200):
    payload = json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    request.send_response(status)
    request.send_header("Content-Type", "application/json")
    request.send_header("Content-Length", str(len(payload)))
    request.end_headers()
    request.wfile.write(payload)


def native_header(path):
    with Path(path).open("rb") as stream:
        head = stream.read(4)
    return head in {b"\x7fELF", b"\xcf\xfa\xed\xfe", b"\xfe\xed\xfa\xcf",
                    b"\xca\xfe\xba\xbe", b"\xca\xfe\xba\xbf"} or head.startswith(b"MZ")


class WebSocket:
    """Small RFC 6455 client for bounded JSON and control frames on IPv4 loopback."""

    def __init__(self, ctx, path, *, port=None, headers=None, timeout=10, label="product"):
        self.ctx = ctx
        self.label = label
        port = port if port is not None else ctx.port
        if not path.startswith("/") or path.startswith("//") or any(ord(char) <= 32 for char in path):
            raise ValueError(f"invalid WebSocket path: {path!r}")
        self.socket = socket.create_connection(("127.0.0.1", port), timeout)
        self.reader = self.socket.makefile("rb")
        key = base64.b64encode(os.urandom(16)).decode("ascii")
        fields = {"host": f"127.0.0.1:{port}", "upgrade": "websocket", "connection": "Upgrade",
                  "sec-websocket-key": key, "sec-websocket-version": "13"}
        fields.update({name.lower(): value for name, value in (headers or {}).items()})
        request = [f"GET {path} HTTP/1.1", *(f"{name}: {value}" for name, value in fields.items())]
        try:
            ctx.event("ws-upgrade-request", path=path, port=port, protocol=label)
            self.socket.sendall(("\r\n".join(request) + "\r\n\r\n").encode("utf-8"))
            status = self.reader.readline(4096).decode("latin1").strip()
            response = {}
            while True:
                line = self.reader.readline(16384)
                if line in (b"\r\n", b""):
                    break
                name, value = line.decode("latin1").split(":", 1)
                response[name.lower()] = value.strip()
            info = None
            if not status.startswith("HTTP/1.1 101 "):
                size = int(response.get("content-length", 0))
                info = self.reader.read(min(size, 8192)).decode(errors="replace")
            ctx.event("ws-upgrade-response", evidence=True, protocol=label, status=status,
                      headers=response, body=info)
            if info and status.startswith("HTTP/1.1 503 ") and any(code in info for code in HOST_ERRORS):
                ctx.block(f"{path}: {status} {info}")
            accept = base64.b64encode(hashlib.sha1(
                (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode("ascii")).digest()).decode("ascii")
            if not status.startswith("HTTP/1.1 101 ") or response.get("sec-websocket-accept") != accept:
                raise AssertionError(f"WebSocket upgrade failed: {status} {response} {info}")
        except BaseException:
            self.close()
            raise

    def close(self):
        self.reader.close()
        self.socket.close()

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.close()

    def _send(self, opcode, data):
        mask = os.urandom(4)
        length = len(data)
        if length < 126:
            prefix = bytes([length | 128])
        elif length < 65536:
            prefix = bytes([126 | 128]) + struct.pack("!H", length)
        else:
            prefix = bytes([127 | 128]) + struct.pack("!Q", length)
        masked = bytes(value ^ mask[index % 4] for index, value in enumerate(data))
        self.socket.sendall(bytes([128 | opcode]) + prefix + mask + masked)

    def send(self, value):
        self.ctx.event("ws-send", protocol=self.label, body=value)
        self._send(1, json.dumps(value, ensure_ascii=False).encode("utf-8"))

    def _read(self, count):
        data = self.reader.read(count)
        if len(data) != count:
            raise AssertionError("WebSocket closed mid-frame")
        return data

    def receive(self):
        fragments = bytearray()
        while True:
            first, second = self._read(2)
            if first & 0x70 or second & 128:
                raise AssertionError("unexpected compression or mask from WebSocket server")
            opcode = first & 0x0F
            length = second & 0x7F
            if length >= 126:
                format = "!H" if length == 126 else "!Q"
                length = struct.unpack(format, self._read(struct.calcsize(format)))[0]
            if length + len(fragments) > RESPONSE_LIMIT:
                raise AssertionError("WebSocket message exceeded evidence limit")
            data = self._read(length)
            if opcode == 8:
                self.ctx.event("ws-close", evidence=True, protocol=self.label,
                               code=int.from_bytes(data[:2], "big"), reason=data[2:].decode(errors="replace"))
                return {"type": "__closed__", "code": int.from_bytes(data[:2], "big")}
            if opcode == 9:
                self._send(10, data)
            if opcode in (0, 1):
                fragments.extend(data)
                if first & 128:
                    value = json.loads(fragments)
                    self.ctx.event("ws-receive", evidence=True, protocol=self.label, body=value)
                    return value

    def until(self, kind, *, limit=96, predicate=None):
        for _ in range(limit):
            frame = self.receive()
            if frame.get("type") == kind and (predicate is None or predicate(frame)):
                return frame
            if frame.get("type") == "__closed__":
                break
        raise AssertionError(f"WebSocket did not deliver {kind!r}")


def chat(ctx, session="native"):
    path = f"/ws/chat?session={quote(session)}"
    return WebSocket(ctx, path, headers={"X-Access-Token": ctx.token})


def cdp(ctx, target_url):
    target = urlsplit(target_url)
    if target.scheme != "ws" or target.hostname != "127.0.0.1":
        raise ValueError(f"DevTools target must be on isolated loopback: {target_url!r}")
    return WebSocket(ctx, target.path, port=target.port, label="desktop-devtools")


def call_cdp(socket, id, method, params=None):
    socket.send({"id": id, "method": method, "params": params or {}})
    for _ in range(150):
        response = socket.receive()
        if response.get("id") == id:
            if "error" in response:
                raise AssertionError(f"{method}: {response['error']}")
            return response["result"]
    raise AssertionError(f"DevTools did not respond to {method}")
