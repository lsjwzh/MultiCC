#!/usr/bin/env python3
"""Zero-compilation streaming multi-touch injector over `adb exec-in`.

Streams raw Linux `struct input_event` frames directly into `/dev/input/eventX`
via a persistent `adb exec-in "cat > /dev/input/eventX"` pipe — achieving smooth
60Hz–120Hz single-finger and multi-finger gestures with sub-millisecond dispatch
overhead and zero NDK / cross-compiler dependencies.

Supports both MT Protocol A (Genymotion default) and MT Protocol B.
"""

from __future__ import annotations

import json
import math
import struct
import subprocess
import time
from pathlib import Path

from device.adb import AdbClient, TouchDeviceInfo

# Linux input event constants (linux/input-event-codes.h)
EV_SYN = 0x00
EV_KEY = 0x01
EV_ABS = 0x03

SYN_REPORT = 0x00
SYN_MT_REPORT = 0x02

BTN_TOUCH = 0x14A

ABS_MT_SLOT = 0x2F
ABS_MT_POSITION_X = 0x35
ABS_MT_POSITION_Y = 0x36
ABS_MT_TRACKING_ID = 0x39
ABS_MT_PRESSURE = 0x3A


def pack_event(ev_type: int, code: int, value: int, is_64bit: bool = True) -> bytes:
    """Pack a single Linux struct input_event (24 bytes on 64-bit, 16 bytes on 32-bit)."""
    # Kernel overrides tv_sec/tv_usec on evdev write, so 0, 0 is standard.
    fmt = "<qqHHi" if is_64bit else "<iiHHi"
    return struct.pack(fmt, 0, 0, ev_type, code, value)


class TouchInjector:
    def __init__(
        self,
        adb: AdbClient,
        touch_info: TouchDeviceInfo,
        log_path: Path | None = None,
        clock_offset_ms: float = 0.0,
    ):
        self.adb = adb
        self.info = touch_info
        self.clock_offset_ms = clock_offset_ms
        self._proc: subprocess.Popen | None = None
        self._seq = 0
        self._active_slots: set[int] = set()
        self._log_file = None
        if log_path is not None:
            log_path.parent.mkdir(parents=True, exist_ok=True)
            self._log_file = open(log_path, "a", encoding="utf-8", buffering=1)

    def __enter__(self) -> "TouchInjector":
        self.open()
        return self

    def __exit__(self, exc_type, exc, tb):
        try:
            self.release_all()
        except Exception:
            pass
        self.close()

    def open(self):
        if self._proc is not None:
            return
        cmd = self.adb._base_cmd() + ["exec-in", f"cat > {self.info.path}"]
        self._proc = subprocess.Popen(
            cmd,
            stdin=subprocess.PIPE,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
            bufsize=0,
        )

    def close(self):
        if self._proc is not None:
            try:
                if self._proc.stdin:
                    self._proc.stdin.close()
                self._proc.wait(timeout=3)
            except Exception:
                try:
                    self._proc.kill()
                except Exception:
                    pass
            self._proc = None
        if self._log_file is not None:
            try:
                self._log_file.close()
            except Exception:
                pass
            self._log_file = None

    def _to_abs(self, x: float, y: float, normalized: bool = True) -> tuple[int, int]:
        if normalized:
            ax = int(round(max(0.0, min(1.0, x)) * self.info.max_x))
            ay = int(round(max(0.0, min(1.0, y)) * self.info.max_y))
        else:
            ax = int(round(max(0, min(self.info.max_x, x))))
            ay = int(round(max(0, min(self.info.max_y, y))))
        return ax, ay

    def _write_bytes(self, payload: bytes):
        if self._proc is None or self._proc.stdin is None:
            raise RuntimeError("TouchInjector pipe is not open")
        self._proc.stdin.write(payload)
        self._proc.stdin.flush()

    def _log_frame(self, gesture: str, phase: str, points: list[tuple[int, int]]):
        if self._log_file is None:
            return
        host_ms = time.time() * 1000.0
        self._seq += 1
        rec = {
            "seq": self._seq,
            "hostTsMs": round(host_ms, 2),
            "deviceTsEstMs": round(host_ms - self.clock_offset_ms, 2),
            "gesture": gesture,
            "phase": phase,
            "points": [[p[0], p[1]] for p in points],
        }
        self._log_file.write(json.dumps(rec) + "\n")

    def send_frame(
        self,
        points: list[tuple[int, int]],
        gesture: str = "raw",
        phase: str = "move",
        pressure: int = 50,
    ):
        """Send one multi-touch snapshot. Empty list lifts all contacts."""
        is64 = self.info.is_64bit
        buf = bytearray()

        if self.info.protocol == "A":
            was_touching = bool(self._active_slots)
            is_touching = bool(points)
            if not points:
                if was_touching:
                    buf += pack_event(EV_KEY, BTN_TOUCH, 0, is64)
                buf += pack_event(EV_SYN, SYN_MT_REPORT, 0, is64)
                buf += pack_event(EV_SYN, SYN_REPORT, 0, is64)
                self._active_slots.clear()
            else:
                if not was_touching:
                    buf += pack_event(EV_KEY, BTN_TOUCH, 1, is64)
                for x, y in points:
                    buf += pack_event(EV_ABS, ABS_MT_POSITION_X, x, is64)
                    buf += pack_event(EV_ABS, ABS_MT_POSITION_Y, y, is64)
                    buf += pack_event(EV_ABS, ABS_MT_PRESSURE, pressure, is64)
                    buf += pack_event(EV_SYN, SYN_MT_REPORT, 0, is64)
                buf += pack_event(EV_SYN, SYN_REPORT, 0, is64)
                self._active_slots = set(range(len(points)))
        else:
            # MT Protocol B (slot-based)
            new_slots = set(range(len(points)))
            for slot in sorted(self._active_slots - new_slots):
                buf += pack_event(EV_ABS, ABS_MT_SLOT, slot, is64)
                buf += pack_event(EV_ABS, ABS_MT_TRACKING_ID, -1, is64)
            for slot, (x, y) in enumerate(points):
                buf += pack_event(EV_ABS, ABS_MT_SLOT, slot, is64)
                if slot not in self._active_slots:
                    buf += pack_event(EV_ABS, ABS_MT_TRACKING_ID, slot + 1, is64)
                buf += pack_event(EV_ABS, ABS_MT_POSITION_X, x, is64)
                buf += pack_event(EV_ABS, ABS_MT_POSITION_Y, y, is64)
                buf += pack_event(EV_ABS, ABS_MT_PRESSURE, pressure, is64)
            if not self._active_slots and new_slots:
                buf += pack_event(EV_KEY, BTN_TOUCH, 1, is64)
            elif self._active_slots and not new_slots:
                buf += pack_event(EV_KEY, BTN_TOUCH, 0, is64)
            buf += pack_event(EV_SYN, SYN_REPORT, 0, is64)
            self._active_slots = new_slots

        self._write_bytes(bytes(buf))
        self._log_frame(gesture, phase, points)

    def release_all(self, gesture: str = "release"):
        self.send_frame([], gesture=gesture, phase="up")

    @staticmethod
    def _sleep_until(target_mono: float):
        rem = target_mono - time.monotonic()
        if rem > 0.001:
            time.sleep(rem)

    # ── High-level gesture primitives ─────────────────────────────────────────

    def tap(self, x: float, y: float, hold_ms: int = 45, normalized: bool = True):
        pt = self._to_abs(x, y, normalized)
        self.send_frame([pt], gesture="tap", phase="down")
        time.sleep(hold_ms / 1000.0)
        self.send_frame([], gesture="tap", phase="up")

    def double_tap(self, x: float, y: float, gap_ms: int = 110, normalized: bool = True):
        self.tap(x, y, hold_ms=40, normalized=normalized)
        time.sleep(gap_ms / 1000.0)
        self.tap(x, y, hold_ms=40, normalized=normalized)

    def swipe_linear(
        self,
        x0: float,
        y0: float,
        x1: float,
        y1: float,
        duration_ms: int = 900,
        hz: int = 60,
        normalized: bool = True,
        gesture: str = "swipe_linear",
    ):
        ax0, ay0 = self._to_abs(x0, y0, normalized)
        ax1, ay1 = self._to_abs(x1, y1, normalized)
        steps = max(2, int(round((duration_ms / 1000.0) * hz)))
        dt = (duration_ms / 1000.0) / steps
        t_start = time.monotonic()
        for i in range(steps + 1):
            frac = i / steps
            x = int(round(ax0 + (ax1 - ax0) * frac))
            y = int(round(ay0 + (ay1 - ay0) * frac))
            phase = "down" if i == 0 else "move"
            self.send_frame([(x, y)], gesture=gesture, phase=phase)
            if i < steps:
                self._sleep_until(t_start + (i + 1) * dt)
        self.send_frame([], gesture=gesture, phase="up")

    def swipe_circle(
        self,
        cx: float = 0.5,
        cy: float = 0.5,
        radius_norm: float = 0.22,
        duration_ms: int = 3000,
        loops: float = 2.0,
        hz: int = 60,
    ):
        """Draw a smooth multi-loop circle to expose pointer lag, jitter, and coalescing."""
        acx, acy = self._to_abs(cx, cy, normalized=True)
        rad_px = int(round(min(self.info.max_x, self.info.max_y) * radius_norm))
        steps = max(12, int(round((duration_ms / 1000.0) * hz)))
        dt = (duration_ms / 1000.0) / steps
        t_start = time.monotonic()
        for i in range(steps + 1):
            angle = (i / steps) * (math.pi * 2.0 * loops)
            x = max(0, min(self.info.max_x, int(round(acx + math.cos(angle) * rad_px))))
            y = max(0, min(self.info.max_y, int(round(acy + math.sin(angle) * rad_px))))
            phase = "down" if i == 0 else "move"
            self.send_frame([(x, y)], gesture="swipe_circle", phase=phase)
            if i < steps:
                self._sleep_until(t_start + (i + 1) * dt)
        self.send_frame([], gesture="swipe_circle", phase="up")

    def long_press_drag(
        self,
        x0: float,
        y0: float,
        x1: float,
        y1: float,
        hold_ms: int = 480,
        drag_ms: int = 1200,
        hz: int = 60,
        normalized: bool = True,
        release: bool = True,
    ):
        """Hold in place past the 400ms long-press threshold, then drag to select/move."""
        ax0, ay0 = self._to_abs(x0, y0, normalized)
        ax1, ay1 = self._to_abs(x1, y1, normalized)
        self.send_frame([(ax0, ay0)], gesture="long_press_drag", phase="down")
        # Re-emit contact periodically during hold so MT Protocol A stays alive
        hold_steps = max(2, hold_ms // 60)
        t_hold = time.monotonic()
        for i in range(1, hold_steps + 1):
            self._sleep_until(t_hold + (i * hold_ms / hold_steps) / 1000.0)
            self.send_frame([(ax0, ay0)], gesture="long_press_drag", phase="hold")

        steps = max(4, int(round((drag_ms / 1000.0) * hz)))
        dt = (drag_ms / 1000.0) / steps
        t_drag = time.monotonic()
        for i in range(1, steps + 1):
            frac = i / steps
            x = int(round(ax0 + (ax1 - ax0) * frac))
            y = int(round(ay0 + (ay1 - ay0) * frac))
            self.send_frame([(x, y)], gesture="long_press_drag", phase="drag")
            if i < steps:
                self._sleep_until(t_drag + (i + 1) * dt)
        if release:
            self.send_frame([], gesture="long_press_drag", phase="up")

    def pinch(
        self,
        cx: float = 0.5,
        cy: float = 0.5,
        r0_norm: float = 0.08,
        r1_norm: float = 0.28,
        duration_ms: int = 800,
        hz: int = 60,
    ):
        """Two-finger symmetric pinch (r1 > r0 zooms in; r1 < r0 zooms out)."""
        acx, acy = self._to_abs(cx, cy, normalized=True)
        span = min(self.info.max_x, self.info.max_y)
        r0 = span * r0_norm
        r1 = span * r1_norm
        steps = max(6, int(round((duration_ms / 1000.0) * hz)))
        dt = (duration_ms / 1000.0) / steps
        t_start = time.monotonic()
        for i in range(steps + 1):
            frac = i / steps
            r = r0 + (r1 - r0) * frac
            # Diagonal pinch avoids purely vertical/horizontal edge clipping
            dx = int(round(r * 0.7071))
            dy = int(round(r * 0.7071))
            p1 = (max(0, min(self.info.max_x, acx - dx)), max(0, min(self.info.max_y, acy - dy)))
            p2 = (max(0, min(self.info.max_x, acx + dx)), max(0, min(self.info.max_y, acy + dy)))
            phase = "down" if i == 0 else "move"
            self.send_frame([p1, p2], gesture="pinch", phase=phase)
            if i < steps:
                self._sleep_until(t_start + (i + 1) * dt)
        self.send_frame([], gesture="pinch", phase="up")

    def two_finger_scroll(
        self,
        x0: float = 0.5,
        y0: float = 0.65,
        x1: float = 0.5,
        y1: float = 0.30,
        spread_norm: float = 0.12,
        duration_ms: int = 900,
        hz: int = 60,
    ):
        """Two parallel fingers moving together to trigger remote wheel scroll."""
        ax0, ay0 = self._to_abs(x0, y0, normalized=True)
        ax1, ay1 = self._to_abs(x1, y1, normalized=True)
        half_spread = int(round(self.info.max_x * spread_norm * 0.5))
        steps = max(6, int(round((duration_ms / 1000.0) * hz)))
        dt = (duration_ms / 1000.0) / steps
        t_start = time.monotonic()
        for i in range(steps + 1):
            frac = i / steps
            cx = int(round(ax0 + (ax1 - ax0) * frac))
            cy = int(round(ay0 + (ay1 - ay0) * frac))
            p1 = (max(0, min(self.info.max_x, cx - half_spread)), cy)
            p2 = (max(0, min(self.info.max_x, cx + half_spread)), cy)
            phase = "down" if i == 0 else "move"
            self.send_frame([p1, p2], gesture="two_finger_scroll", phase=phase)
            if i < steps:
                self._sleep_until(t_start + (i + 1) * dt)
        self.send_frame([], gesture="two_finger_scroll", phase="up")
