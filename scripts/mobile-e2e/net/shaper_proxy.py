#!/usr/bin/env python3
"""Host-side bidirectional TCP/WebSocket network shaper proxy.

Gives millisecond-accurate independent downlink/uplink rate limiting, latency,
jitter, and temporary blackout simulation without relying on emulator kernel
tc-tbf or ifb modules. Works transparently with HTTP, WebSocket, and adb reverse.

Zero external dependencies (Python 3 asyncio standard library).
"""

from __future__ import annotations

import argparse
import asyncio
import json
import random
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from net.profiles import PROFILES, NetProfile, resolve_profile  # noqa: E402


CHUNK_BYTES = 4096


class TokenBucket:
    """Smooth token bucket pacer for realistic TCP/WS bandwidth throttling."""

    def __init__(self):
        self._tokens = 0.0
        self._last_ts = time.monotonic()

    async def consume(self, nbytes: int, kbps_getter):
        while True:
            kbps = kbps_getter()
            if kbps <= 0:
                self._last_ts = time.monotonic()
                return
            rate_bps = (kbps * 1000.0) / 8.0
            burst = max(CHUNK_BYTES * 2, rate_bps * 0.12)
            now = time.monotonic()
            elapsed = max(0.0, now - self._last_ts)
            self._last_ts = now
            self._tokens = min(burst, self._tokens + elapsed * rate_bps)
            if self._tokens >= nbytes:
                self._tokens -= nbytes
                return
            deficit = nbytes - self._tokens
            wait_s = min(deficit / rate_bps, 0.25)
            await asyncio.sleep(max(0.002, wait_s))


class ShaperState:
    def __init__(self, target_host: str, target_port: int, profile: NetProfile, log_path: Path | None):
        self.target_host = target_host
        self.target_port = target_port
        self.profile = profile
        self.blackout_until = 0.0
        self.active_conns = 0
        self.down_bytes_window = 0
        self.up_bytes_window = 0
        self.total_down_bytes = 0
        self.total_up_bytes = 0
        self.log_path = log_path
        self._log_file = None
        if log_path is not None:
            log_path.parent.mkdir(parents=True, exist_ok=True)
            self._log_file = open(log_path, "a", encoding="utf-8", buffering=1)

    def close(self):
        if self._log_file is not None:
            try:
                self._log_file.close()
            except Exception:
                pass
            self._log_file = None

    def is_blackout(self) -> bool:
        return self.profile.blackout or time.monotonic() < self.blackout_until

    def set_profile(self, profile: NetProfile):
        self.profile = profile
        if not profile.blackout:
            self.blackout_until = 0.0

    def trigger_blackout(self, duration_ms: int):
        self.blackout_until = time.monotonic() + max(0, duration_ms) / 1000.0

    def one_way_delay_s(self) -> float:
        base_ms = self.profile.rtt_ms / 2.0
        jitter_ms = self.profile.jitter_ms / 2.0
        if base_ms <= 0 and jitter_ms <= 0:
            return 0.0
        delay_ms = max(0.0, base_ms + random.uniform(-jitter_ms, jitter_ms))
        return delay_ms / 1000.0

    def snapshot_and_reset_window(self, interval_s: float) -> dict:
        down_b = self.down_bytes_window
        up_b = self.up_bytes_window
        self.down_bytes_window = 0
        self.up_bytes_window = 0
        row = {
            "hostTsMs": int(time.time() * 1000),
            "profile": self.profile.name,
            "blackout": self.is_blackout(),
            "downLimitKbps": self.profile.down_kbps,
            "upLimitKbps": self.profile.up_kbps,
            "rttMs": self.profile.rtt_ms,
            "jitterMs": self.profile.jitter_ms,
            "downKbpsActual": round((down_b * 8.0) / max(0.001, interval_s) / 1000.0, 1),
            "upKbpsActual": round((up_b * 8.0) / max(0.001, interval_s) / 1000.0, 1),
            "totalDownBytes": self.total_down_bytes,
            "totalUpBytes": self.total_up_bytes,
            "activeConns": self.active_conns,
        }
        if self._log_file is not None:
            self._log_file.write(json.dumps(row) + "\n")
        return row


async def pipe_stream(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    state: ShaperState,
    direction: str,
    bucket: TokenBucket,
):
    """Forward TCP bytes in one direction with smooth rate limiting & delay."""
    kbps_getter = (lambda: state.profile.down_kbps) if direction == "down" else (lambda: state.profile.up_kbps)
    # Use a bounded FIFO queue so latency is applied per chunk without reordering TCP stream.
    q: asyncio.Queue[tuple[float, bytes] | None] = asyncio.Queue(maxsize=256)

    async def producer():
        try:
            while True:
                data = await reader.read(CHUNK_BYTES)
                if not data:
                    break
                # Wait out blackout stalls before releasing bytes
                while state.is_blackout():
                    await asyncio.sleep(0.05)
                await bucket.consume(len(data), kbps_getter)
                release_at = time.monotonic() + state.one_way_delay_s()
                await q.put((release_at, data))
        except (asyncio.CancelledError, ConnectionError, OSError):
            pass
        finally:
            await q.put(None)

    async def consumer():
        try:
            while True:
                item = await q.get()
                if item is None:
                    break
                release_at, data = item
                wait_s = release_at - time.monotonic()
                if wait_s > 0.001:
                    await asyncio.sleep(wait_s)
                while state.is_blackout():
                    await asyncio.sleep(0.05)
                writer.write(data)
                await writer.drain()
                n = len(data)
                if direction == "down":
                    state.down_bytes_window += n
                    state.total_down_bytes += n
                else:
                    state.up_bytes_window += n
                    state.total_up_bytes += n
        except (asyncio.CancelledError, ConnectionError, OSError):
            pass
        finally:
            try:
                if writer.can_write_eof():
                    writer.write_eof()
            except Exception:
                pass

    prod = asyncio.create_task(producer())
    cons = asyncio.create_task(consumer())
    await asyncio.gather(prod, cons, return_exceptions=True)


async def handle_proxy_client(
    client_reader: asyncio.StreamReader,
    client_writer: asyncio.StreamWriter,
    state: ShaperState,
    down_bucket: TokenBucket,
    up_bucket: TokenBucket,
):
    state.active_conns += 1
    upstream_writer = None
    try:
        upstream_reader, upstream_writer = await asyncio.open_connection(
            state.target_host, state.target_port
        )
        t_up = asyncio.create_task(
            pipe_stream(client_reader, upstream_writer, state, "up", up_bucket)
        )
        t_down = asyncio.create_task(
            pipe_stream(upstream_reader, client_writer, state, "down", down_bucket)
        )
        await asyncio.gather(t_up, t_down, return_exceptions=True)
    except Exception:
        pass
    finally:
        state.active_conns = max(0, state.active_conns - 1)
        for w in (client_writer, upstream_writer):
            if w is not None:
                try:
                    w.close()
                    await w.wait_closed()
                except Exception:
                    pass


async def handle_control_http(
    reader: asyncio.StreamReader,
    writer: asyncio.StreamWriter,
    state: ShaperState,
):
    """Minimal HTTP/1.1 JSON control plane: GET /status, POST /profile, POST /blackout."""
    try:
        req_line = await asyncio.wait_for(reader.readline(), timeout=5.0)
        if not req_line:
            return
        parts = req_line.decode("utf-8", errors="replace").strip().split(" ")
        if len(parts) < 2:
            return
        method, path = parts[0], parts[1].split("?")[0]
        content_len = 0
        while True:
            hdr = await asyncio.wait_for(reader.readline(), timeout=5.0)
            if not hdr or hdr in (b"\r\n", b"\n"):
                break
            if hdr.lower().startswith(b"content-length:"):
                content_len = int(hdr.split(b":", 1)[1].strip() or "0")
        body_raw = await asyncio.wait_for(reader.readexactly(content_len), timeout=5.0) if content_len > 0 else b"{}"

        status_line = "200 OK"
        if method == "GET" and path == "/status":
            resp = {
                "ok": True,
                "profile": state.profile.to_dict(),
                "blackout": state.is_blackout(),
                "activeConns": state.active_conns,
                "totalDownBytes": state.total_down_bytes,
                "totalUpBytes": state.total_up_bytes,
                "availableProfiles": list(PROFILES.keys()),
            }
        elif method == "POST" and path == "/profile":
            payload = json.loads(body_raw.decode("utf-8"))
            name = payload.get("name", state.profile.name)
            overrides = payload.get("overrides")
            prof = resolve_profile(name, overrides)
            state.set_profile(prof)
            resp = {"ok": True, "profile": prof.to_dict()}
        elif method == "POST" and path == "/blackout":
            payload = json.loads(body_raw.decode("utf-8"))
            ms = int(payload.get("durationMs", 3000))
            state.trigger_blackout(ms)
            resp = {"ok": True, "blackoutMs": ms}
        else:
            status_line = "404 Not Found"
            resp = {"ok": False, "error": "not_found"}

        out = json.dumps(resp).encode("utf-8")
        headers = (
            f"HTTP/1.1 {status_line}\r\n"
            "Content-Type: application/json\r\n"
            f"Content-Length: {len(out)}\r\n"
            "Connection: close\r\n\r\n"
        ).encode("utf-8")
        writer.write(headers + out)
        await writer.drain()
    except Exception as exc:
        err = json.dumps({"ok": False, "error": str(exc)}).encode("utf-8")
        writer.write(
            f"HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {len(err)}\r\nConnection: close\r\n\r\n".encode("utf-8")
            + err
        )
        try:
            await writer.drain()
        except Exception:
            pass
    finally:
        try:
            writer.close()
            await writer.wait_closed()
        except Exception:
            pass


async def telemetry_loop(state: ShaperState, interval_s: float = 0.5):
    while True:
        await asyncio.sleep(interval_s)
        state.snapshot_and_reset_window(interval_s)


async def run_proxy(args):
    profile = resolve_profile(args.profile)
    log_path = Path(args.log) if args.log else None
    state = ShaperState(args.target_host, args.target_port, profile, log_path)
    down_bucket = TokenBucket()
    up_bucket = TokenBucket()

    proxy_server = await asyncio.start_server(
        lambda r, w: handle_proxy_client(r, w, state, down_bucket, up_bucket),
        host=args.listen_host,
        port=args.listen_port,
    )
    ctrl_server = await asyncio.start_server(
        lambda r, w: handle_control_http(r, w, state),
        host="127.0.0.1",
        port=args.control_port,
    )

    listen_port = proxy_server.sockets[0].getsockname()[1]
    ctrl_port = ctrl_server.sockets[0].getsockname()[1]
    print(
        json.dumps(
            {
                "ready": True,
                "listenHost": args.listen_host,
                "listenPort": listen_port,
                "controlPort": ctrl_port,
                "target": f"{args.target_host}:{args.target_port}",
                "profile": profile.name,
            }
        ),
        flush=True,
    )

    telem_task = asyncio.create_task(telemetry_loop(state))
    try:
        async with proxy_server, ctrl_server:
            await asyncio.gather(
                proxy_server.serve_forever(),
                ctrl_server.serve_forever(),
            )
    except (KeyboardInterrupt, asyncio.CancelledError):
        pass
    finally:
        telem_task.cancel()
        state.close()


def main():
    parser = argparse.ArgumentParser(description="Bidirectional TCP/WS network shaper proxy")
    parser.add_argument("--listen-host", default="127.0.0.1")
    parser.add_argument("--listen-port", type=int, default=18080)
    parser.add_argument("--control-port", type=int, default=18081)
    parser.add_argument("--target-host", default="127.0.0.1")
    parser.add_argument("--target-port", type=int, default=3000)
    parser.add_argument("--profile", default="lan-clean")
    parser.add_argument("--log", default="", help="Optional JSONL telemetry output path")
    args = parser.parse_args()
    try:
        asyncio.run(run_proxy(args))
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
