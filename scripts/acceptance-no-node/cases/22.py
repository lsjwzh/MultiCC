import base64
import hashlib
import io
import json
import os
import socket
import struct
import wave


def send_frame(sock, opcode, data, masked=False):
    size = len(data)
    header = bytes([0x80 | opcode, (128 if masked else 0) | min(size, 126)])
    if size >= 126:
        header += struct.pack(">H", size)
    if masked:
        key = os.urandom(4)
        header += key
        data = bytes(b ^ key[i % 4] for i, b in enumerate(data))
    sock.sendall(header + data)


def read_frame(stream):
    head = stream.read(2)
    if len(head) != 2:
        raise EOFError("语音连接提前关闭")
    size = head[1] & 127
    if size == 126:
        size = struct.unpack(">H", stream.read(2))[0]
    elif size == 127:
        size = struct.unpack(">Q", stream.read(8))[0]
    if size > 1024 * 1024:
        raise ValueError("语音帧过长")
    key = stream.read(4) if head[1] & 128 else None
    data = stream.read(size)
    if key:
        data = bytes(b ^ key[i % 4] for i, b in enumerate(data))
    return head[0] & 15, data


def run(ctx):
    pcm = b"\x20\x00\xe0\xff" * 160
    wav = io.BytesIO()
    with wave.open(wav, "wb") as writer:
        writer.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
        writer.writeframes(pcm)
    audio = wav.getvalue()
    seen = []

    def peer(req):
        if req.path == "/audio/transcriptions":
            body = req.rfile.read(int(req.headers["Content-Length"]))
            seen.append(("http", audio in body, req.headers.get("Authorization")))
            req.send_response(200)
            req.send_header("Content-Type", "application/json")
            req.end_headers()
            req.wfile.write(b'{"text":"local audio proof"}')
            return
        key = req.headers["Sec-WebSocket-Key"]
        accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest())
        req.protocol_version = "HTTP/1.1"
        req.send_response(101)
        req.send_header("Upgrade", "websocket")
        req.send_header("Connection", "Upgrade")
        req.send_header("Sec-WebSocket-Accept", accept.decode())
        req.end_headers()
        req.connection.settimeout(8)
        while True:
            opcode, data = read_frame(req.rfile)
            if opcode == 2:
                seen.append(("pcm", data == pcm))
            elif opcode == 8:
                break
            elif opcode == 1 and json.loads(data).get("is_speaking") is False:
                send_frame(req.connection, 1, b'{"mode":"2pass-offline","text":"voice proof","is_final":true}')
                break
        req.close_connection = True

    with ctx.fixture(peer) as base:
        ctx.gateway(env={"WHISPER_API_KEY": "synthetic-voice", "WHISPER_BASE_URL": base,
                         "ASR_PROVIDER": "funasr", "FUNASR_WS_URL": base.replace("http:", "ws:") + "/stream"})
        with ctx.case("voice-asr-roundtrip"):
            body = (b'--voice\r\nContent-Disposition: form-data; name="file"; filename="clip.wav"\r\n'
                    b'Content-Type: audio/wav\r\n\r\n' + audio + b'\r\n--voice--\r\n')
            result = ctx.http("POST", "/api/voice/stt", body, headers={
                "Content-Type": "multipart/form-data; boundary=voice"})
            ctx.require(result.status == 200 and result.json()["text"] == "local audio proof"
                        and ("http", True, "Bearer synthetic-voice") in seen, "Whisper 收到合成 WAV 并返回转写")
        with ctx.case("voice-session-lifecycle"):
            with socket.create_connection(("127.0.0.1", ctx.port), timeout=8) as sock, sock.makefile("rb") as stream:
                key = base64.b64encode(os.urandom(16)).decode()
                sock.sendall((f"GET /ws/voice HTTP/1.1\r\nHost: localhost:{ctx.port}\r\n"
                              f"Authorization: Bearer {ctx.token}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n"
                              f"Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: {key}\r\n\r\n").encode())
                status = stream.readline().decode().strip()
                ctx.event("voice-upgrade", evidence=True, status=status)
                ctx.require(status.split()[1] == "101", "语音 WebSocket 握手成功")
                while stream.readline() not in (b"\r\n", b""):
                    pass
                send_frame(sock, 1, b'{"type":"start","provider":"funasr","lang":"zh"}', True)
                ctx.require(json.loads(read_frame(stream)[1])["type"] == "ready", "语音会话已就绪")
                send_frame(sock, 2, pcm, True)
                send_frame(sock, 1, b'{"type":"stop"}', True)
                for _ in range(12):
                    opcode, data = read_frame(stream)
                    if opcode != 1:
                        continue
                    event = json.loads(data)
                    ctx.event("voice-result", evidence=True, payload=event)
                    if event["type"] == "done":
                        ctx.require(event.get("text") == "voice proof" and ("pcm", True) in seen,
                                    "结束前转发音频并交付最终文本")
                        break
                else:
                    raise AssertionError("语音会话缺少结束回执")
