#!/usr/bin/env python3
"""Mac-side Target Arena HTTP server & host pointer/selection event collector.

Serves arena.html with a 24-bit visual timecode barcode and collects pointer,
wheel, selection, and heartbeat events into a JSONL file. Supports live mode
switching via Server-Sent Events (/api/control-stream).

Zero external dependencies (Python 3 standard library only).
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import sys
import threading
import time
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse


ARENA_HTML_PATH = Path(__file__).with_name("arena.html")


class ArenaState:
    def __init__(self, log_path: Path, initial_mode: str = "cursor-grid"):
        self.log_path = log_path
        self.log_path.parent.mkdir(parents=True, exist_ok=True)
        self.mode = initial_mode
        self.lock = threading.Lock()
        self.subscribers: list[queue.Queue[str]] = []
        self.event_count = 0
        self.last_buttons = 0
        self.last_event_ts_ms = 0
        self._log_file = open(self.log_path, "a", encoding="utf-8", buffering=1)

    def close(self):
        with self.lock:
            try:
                self._log_file.close()
            except Exception:
                pass

    def ingest(self, events: list[dict]) -> int:
        written = 0
        now_ms = int(time.time() * 1000)
        with self.lock:
            for ev in events:
                if not isinstance(ev, dict):
                    continue
                ev.setdefault("serverRecvMs", now_ms)
                self._log_file.write(json.dumps(ev, ensure_ascii=False) + "\n")
                written += 1
                self.event_count += 1
                self.last_event_ts_ms = ev.get("hostTsMs", now_ms)
                if "buttons" in ev and isinstance(ev["buttons"], (int, float)):
                    self.last_buttons = int(ev["buttons"])
        return written

    def broadcast(self, payload: dict):
        data = f"data: {json.dumps(payload, ensure_ascii=False)}\n\n"
        with self.lock:
            if payload.get("type") == "mode" and payload.get("mode"):
                self.mode = payload["mode"]
            dead = []
            for q in self.subscribers:
                try:
                    q.put_nowait(data)
                except queue.Full:
                    dead.append(q)
            for q in dead:
                self.subscribers.remove(q)

    def subscribe(self) -> queue.Queue[str]:
        q: queue.Queue[str] = queue.Queue(maxsize=64)
        with self.lock:
            self.subscribers.append(q)
            q.put_nowait(f"data: {json.dumps({'type': 'mode', 'mode': self.mode})}\n\n")
        return q

    def unsubscribe(self, q: queue.Queue[str]):
        with self.lock:
            if q in self.subscribers:
                self.subscribers.remove(q)


def make_handler(state: ArenaState):
    arena_bytes = ARENA_HTML_PATH.read_bytes()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, format, *args):
            # Suppress noisy access logs during high-frequency ingestion
            pass

        def _send_json(self, obj: dict, status: int = HTTPStatus.OK):
            body = json.dumps(obj, ensure_ascii=False).encode("utf-8")
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            self.wfile.write(body)

        def _read_json(self) -> dict:
            length = int(self.headers.get("Content-Length", "0") or "0")
            raw = self.rfile.read(length) if length > 0 else b"{}"
            return json.loads(raw.decode("utf-8"))

        def do_GET(self):
            parsed = urlparse(self.path)
            if parsed.path in ("/", "/arena.html"):
                self.send_response(HTTPStatus.OK)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(arena_bytes)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(arena_bytes)
                return

            if parsed.path == "/api/health":
                with state.lock:
                    info = {
                        "ok": True,
                        "mode": state.mode,
                        "eventCount": state.event_count,
                        "lastButtons": state.last_buttons,
                        "lastEventTsMs": state.last_event_ts_ms,
                        "subscribers": len(state.subscribers),
                        "hostNowMs": int(time.time() * 1000),
                    }
                self._send_json(info)
                return

            if parsed.path == "/api/control-stream":
                self.send_response(HTTPStatus.OK)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.send_header("Cache-Control", "no-cache")
                self.send_header("Connection", "keep-alive")
                self.end_headers()
                q = state.subscribe()
                try:
                    while True:
                        try:
                            msg = q.get(timeout=15)
                            self.wfile.write(msg.encode("utf-8"))
                            self.wfile.flush()
                        except queue.Empty:
                            self.wfile.write(b": keepalive\n\n")
                            self.wfile.flush()
                except (BrokenPipeError, ConnectionResetError, OSError):
                    pass
                finally:
                    state.unsubscribe(q)
                return

            self._send_json({"ok": False, "error": "not_found"}, HTTPStatus.NOT_FOUND)

        def do_POST(self):
            parsed = urlparse(self.path)
            try:
                body = self._read_json()
            except Exception as exc:
                self._send_json({"ok": False, "error": str(exc)}, HTTPStatus.BAD_REQUEST)
                return

            if parsed.path == "/api/ingest":
                events = body.get("events", [])
                if not isinstance(events, list):
                    self._send_json({"ok": False, "error": "events must be list"}, HTTPStatus.BAD_REQUEST)
                    return
                count = state.ingest(events)
                self._send_json({"ok": True, "written": count})
                return

            if parsed.path == "/api/mode":
                mode = body.get("mode")
                if mode not in ("cursor-grid", "static", "scroll-60", "high-entropy"):
                    self._send_json({"ok": False, "error": f"invalid mode: {mode}"}, HTTPStatus.BAD_REQUEST)
                    return
                state.broadcast({"type": "mode", "mode": mode})
                self._send_json({"ok": True, "mode": mode})
                return

            if parsed.path == "/api/reset":
                state.broadcast({"type": "reset"})
                self._send_json({"ok": True})
                return

            self._send_json({"ok": False, "error": "not_found"}, HTTPStatus.NOT_FOUND)

    return Handler


def main():
    parser = argparse.ArgumentParser(description="MultiCC Mobile E2E Target Arena server")
    parser.add_argument("--host", default="127.0.0.1")
    parser.add_argument("--port", type=int, default=18790)
    parser.add_argument("--log", required=True, help="Output JSONL path for host events")
    parser.add_argument("--mode", default="cursor-grid")
    args = parser.parse_args()

    state = ArenaState(Path(args.log), initial_mode=args.mode)
    server = ThreadingHTTPServer((args.host, args.port), make_handler(state))
    actual_port = server.server_address[1]
    ready_payload = {
        "ready": True,
        "url": f"http://{args.host}:{actual_port}/?mode={args.mode}",
        "port": actual_port,
        "log": str(Path(args.log).resolve()),
    }
    print(json.dumps(ready_payload), flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        state.close()


if __name__ == "__main__":
    main()
