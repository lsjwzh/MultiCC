"""Local HTTP and WS peers for the five messaging wire protocols."""

import base64
import hashlib
import json
import struct
import threading
from urllib.parse import urlsplit

from wire import mock_json


PLATFORMS = ("wechat", "telegram", "discord", "slack", "feishu")
PEERS = {
    "wechat": ("wx-allowed", "wx-allowed"),
    "telegram": ("42", "43"),
    "discord": ("4201", "4301"),
    "slack": ("U_ALLOWED", "D_ALLOWED"),
    "feishu": ("ou_allowed", "oc_allowed"),
}
TOKEN = "12345:isolated-fixture"


def json_bytes(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8")


def varint(number):
    out = bytearray()
    while number >= 128:
        out.append((number & 127) | 128)
        number >>= 7
    return bytes(out) + bytes((number,))


def octets(field, value):
    return varint(field * 8 + 2) + varint(len(value)) + value


def feishu_frame(kind, payload=b"", *, method=0, sequence=0, log=0, extra=()):
    headers = ((b"type", kind), *extra)
    return b"".join(
        varint(index * 8) + varint(value)
        for index, value in enumerate((sequence, log, 17, method), 1)
    ) + b"".join(
        octets(5, octets(1, key) + octets(2, value)) for key, value in headers
    ) + octets(8, payload)


def read_varint(data, cursor):
    number = 0
    for shift in range(0, 70, 7):
        byte = data[cursor]
        cursor += 1
        number |= (byte & 127) << shift
        if byte < 128:
            return number, cursor
    raise AssertionError("invalid Feishu varint")


def feishu_fields(data):
    cursor = 0
    out = {}
    while cursor < len(data):
        tag, cursor = read_varint(data, cursor)
        value, cursor = read_varint(data, cursor)
        if tag % 8 == 2:
            end = cursor + value
            value, cursor = data[cursor:end], end
        else:
            assert tag % 8 == 0
        out.setdefault(tag // 8, []).append(value)
    return out


class Socket:
    def __init__(self, request):
        self.request = request
        key = request.headers["Sec-WebSocket-Key"]
        accept = base64.b64encode(hashlib.sha1(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()
        ).digest()).decode()
        assert request.headers["Upgrade"].lower() == "websocket"
        request.protocol_version = "HTTP/1.1"
        request.connection.settimeout(8)
        request.send_response(101)
        request.send_header("Upgrade", "websocket")
        request.send_header("Connection", "Upgrade")
        request.send_header("Sec-WebSocket-Accept", accept)
        request.end_headers()
        request.close_connection = True

    def send(self, opcode, body):
        size = len(body)
        prefix = bytes((128 | opcode, size if size < 126 else 126))
        if size >= 126:
            prefix += struct.pack("!H", size)
        self.request.wfile.write(prefix + body)
        self.request.wfile.flush()

    def json(self, value):
        self.send(1, json_bytes(value))

    def receive(self):
        reader = self.request.rfile
        header = reader.read(2)
        if len(header) != 2:
            raise EOFError
        opcode, size = header
        assert opcode & 128 and size & 128
        size &= 127
        if size == 126:
            size = struct.unpack("!H", reader.read(2))[0]
        elif size == 127:
            size = struct.unpack("!Q", reader.read(8))[0]
        assert size < 65536
        mask = reader.read(4)
        data = reader.read(size)
        return opcode & 15, bytes(item ^ mask[i % 4] for i, item in enumerate(data))

    def read_json(self):
        opcode, payload = self.receive()
        assert opcode == 1
        return json.loads(payload)


class Peer:
    def __init__(self):
        self.lock = threading.Lock()
        self.phase = 0
        self.inputs = []
        self.output = []
        self.errors = []
        self.connections = {}
        self.active = set()
        self.acks = []
        self.poll_failures = set()
        self.send_failure = False

    def update(self, phase):
        with self.lock:
            self.phase = phase

    def snapshot(self):
        with self.lock:
            return (list(self.inputs), list(self.output), list(self.errors),
                    dict(self.connections), list(self.acks))

    def sockets_closed(self):
        with self.lock:
            return not self.active

    def output_for(self, platform, target, text, request):
        with self.lock:
            fail = platform == "telegram" and self.phase >= 1 and not self.send_failure
            if fail:
                self.send_failure = True
            self.output.append((platform, str(target), text, not fail))
        if fail:
            mock_json(request, {"ok": False, "description": "fixture refusal"}, 500)
        else:
            mock_json(request, {"ok": True, "code": 0} if platform != "discord"
                      else {"id": "fixture-message"})

    def handler(self, request):
        try:
            self.route(request)
        except (BrokenPipeError, ConnectionResetError, EOFError, TimeoutError):
            request.close_connection = True
        except (AssertionError, ValueError, KeyError, IndexError, struct.error) as error:
            with self.lock:
                self.errors.append((request.path, repr(error)))
            raise

    def route(self, request):
        path = urlsplit(request.path).path
        length = int(request.headers.get("Content-Length", "0"))
        body = json.loads(request.rfile.read(length)) if length else {}
        host = "ws://" + request.headers["Host"]
        with self.lock:
            phase = self.phase
            self.inputs.append((path, phase, body.get("get_updates_buf", body.get("offset"))))
        if path.startswith("/ws/"):
            socket_id = id(request)
            with self.lock:
                self.active.add(socket_id)
            try:
                self.socket(request, path.split("/")[2])
            finally:
                with self.lock:
                    self.active.remove(socket_id)
        elif path == "/bot" + TOKEN + "/getUpdates":
            if self.disconnect_poll("telegram", phase, request):
                return
            assert body["timeout"] == 35 and body["allowed_updates"] == ["message"]
            first = self.telegram(101, "channel prompt")
            if phase == 0:
                batch = [first, self.telegram(102, "DENIED", sender=90),
                         self.telegram(103, "DENIED", chat=90)]
            elif phase == 1:
                batch = [first, self.telegram(104, "/status")]
            else:
                batch = [self.telegram(104, "/status")]
            mock_json(request, {"ok": True, "result": batch if body["offset"] <= batch[-1]["update_id"] else []})
        elif path == "/bot" + TOKEN + "/sendMessage":
            self.output_for("telegram", body["chat_id"], body["text"], request)
        elif path == "/ilink/bot/getupdates":
            if self.disconnect_poll("wechat", phase, request):
                return
            assert request.headers["Authorization"] == "Bearer " + TOKEN
            assert request.headers["AuthorizationType"] == "ilink_bot_token"
            assert body["base_info"]["channel_version"] == "1.0.2"
            batch = [self.wechat("wx-1", "/help"), self.wechat("wx-denied", "DENIED", "wx-denied")]
            if phase == 1:
                batch.append(self.wechat("wx-2", "/status"))
            cursor = "wx-" + str(phase + 1)
            mock_json(request, {"ret": 0, "get_updates_buf": cursor,
                                "msgs": batch if body["get_updates_buf"] != cursor else []})
        elif path == "/ilink/bot/sendmessage":
            msg = body["msg"]
            assert msg["context_token"] == "fixture-wx-context" and msg["message_type"] == 2
            self.output_for("wechat", msg["to_user_id"], msg["item_list"][0]["text_item"]["text"], request)
        elif path == "/api/v10/gateway/bot":
            assert request.headers["Authorization"] == "Bot " + TOKEN
            mock_json(request, {"url": host + "/ws/discord"})
        elif path == "/api/v10/channels/4301/messages":
            assert request.headers["Authorization"] == "Bot " + TOKEN
            assert body["enforce_nonce"] and body["nonce"] and body["allowed_mentions"]["parse"] == []
            self.output_for("discord", "4301", body["content"], request)
        elif path == "/api/apps.connections.open":
            assert request.headers["Authorization"] == "Bearer xapp-isolated"
            mock_json(request, {"ok": True, "url": host + "/ws/slack"})
        elif path == "/api/chat.postMessage":
            assert request.headers["Authorization"] == "Bearer " + TOKEN
            self.output_for("slack", body["channel"], body["text"], request)
        elif path == "/callback/ws/endpoint":
            assert body == {"AppID": "cli_fixture", "AppSecret": "isolated-secret"}
            mock_json(request, {"code": 0, "data": {"URL": host + "/ws/feishu?service_id=17",
                                                    "ClientConfig": {"PingInterval": 1}}})
        elif path == "/open-apis/auth/v3/tenant_access_token/internal":
            assert body == {"app_id": "cli_fixture", "app_secret": "isolated-secret"}
            mock_json(request, {"code": 0, "tenant_access_token": "fixture-tenant"})
        elif path == "/open-apis/im/v1/messages":
            assert request.headers["Authorization"] == "Bearer fixture-tenant"
            assert urlsplit(request.path).query == "receive_id_type=chat_id"
            self.output_for("feishu", body["receive_id"], json.loads(body["content"])["text"], request)
        else:
            raise AssertionError("unrecognized channel fixture path " + path)

    def disconnect_poll(self, platform, phase, request):
        with self.lock:
            if phase != 1 or platform in self.poll_failures:
                return False
            self.poll_failures.add(platform)
        request.close_connection = True
        return True

    @staticmethod
    def telegram(ident, text, sender=42, chat=43):
        return {"update_id": ident, "message": {"message_id": ident, "text": text,
                "from": {"id": sender, "is_bot": False}, "chat": {"id": chat, "type": "private"}}}

    @staticmethod
    def wechat(ident, text, sender="wx-allowed"):
        return {"message_id": ident, "message_type": 1, "from_user_id": sender,
                "context_token": "fixture-wx-context",
                "item_list": [{"type": 1, "text_item": {"text": text}}]}

    def socket(self, request, platform):
        socket = Socket(request)
        with self.lock:
            count = self.connections.get(platform, 0) + 1
            self.connections[platform] = count
        if platform == "discord":
            socket.json({"op": 10, "d": {"heartbeat_interval": 1000}})
            login = socket.read_json()
            assert login["d"]["token"] == TOKEN
            if count == 1:
                assert login["op"] == 2 and login["d"]["intents"] & (1 << 15)
                socket.json({"op": 0, "t": "READY", "s": 1, "d": {"session_id": "discord-fixture",
                    "resume_gateway_url": "ws://" + request.headers["Host"] + "/ws/discord"}})
            else:
                assert login["op"] == 6 and login["d"]["session_id"] == "discord-fixture"
                socket.json({"op": 0, "t": "RESUMED", "s": 10, "d": {}})
        elif platform == "slack":
            socket.json({"type": "hello"})
        else:
            self.feishu_ping(socket)
        first = count == 1
        self.deliver(socket, platform, 2, "/help", first)
        if first:
            self.deliver(socket, platform, 3, "DENIED", first, denied=True)
        else:
            self.deliver(socket, platform, 11, "/status", first)
        # Stay connected while the acceptance caller inspects both sides.
        while True:
            with self.lock:
                phase = self.phase
            if first and phase >= 1:
                if platform == "discord":
                    socket.json({"op": 7})
                elif platform == "slack":
                    socket.json({"type": "disconnect", "reason": "refresh_requested"})
                else:
                    socket.send(8, struct.pack("!H", 1012))
                return
            if platform == "discord":
                frame = socket.read_json()
                assert frame["op"] == 1
                socket.json({"op": 11})
            elif platform == "slack":
                socket.send(9, b"fixture-heartbeat")
                assert socket.receive() == (10, b"fixture-heartbeat")
                threading.Event().wait(0.1)
            else:
                self.feishu_ping(socket)

    @staticmethod
    def feishu_ping(socket):
        opcode, data = socket.receive()
        assert opcode == 2 and feishu_fields(data)[4] == [0]
        socket.send(2, feishu_frame(b"pong"))

    def deliver(self, socket, platform, sequence, text, first, denied=False):
        sender, conversation = PEERS[platform]
        if denied:
            conversation = "9999" if platform == "discord" else "DENIED_ROOM"
        ident = str(sequence)
        if platform == "discord":
            socket.json({"op": 0, "t": "MESSAGE_CREATE", "s": sequence, "d": {
                "id": ident, "author": {"id": sender, "bot": False},
                "channel_id": conversation, "content": text}})
        elif platform == "slack":
            envelope = "envelope-" + ident + ("-a" if first else "-b")
            socket.json({"type": "events_api", "envelope_id": envelope,
                "payload": {"event_id": ident, "event": {"type": "message", "channel": conversation,
                            "user": sender, "text": text}}})
            assert socket.read_json() == {"envelope_id": envelope}
        else:
            event = json_bytes({
                "header": {"event_type": "im.message.receive_v1", "event_id": ident},
                "event": {"sender": {"sender_type": "user", "sender_id": {"open_id": sender}},
                          "message": {"message_id": ident, "chat_id": conversation,
                                      "message_type": "text", "content": json.dumps({"text": text})}},
            })
            extra = ((b"sum", b"2"), (b"message_id", ident.encode()))
            split = len(event) // 2
            for fragment, part in enumerate((event[:split], event[split:])):
                socket.send(2, feishu_frame(b"event", part, method=1, sequence=sequence, log=sequence,
                    extra=extra + ((b"seq", str(fragment).encode()),)))
            while True:
                opcode, data = socket.receive()
                assert opcode == 2
                ack = feishu_fields(data)
                if ack[4] == [0]:
                    socket.send(2, feishu_frame(b"pong"))
                    continue
                assert ack[1] == [sequence] and ack[2] == [sequence] and json.loads(ack[8][0])["code"] == 200
                break
        if platform != "discord":
            with self.lock:
                self.acks.append((platform, ident, first))
