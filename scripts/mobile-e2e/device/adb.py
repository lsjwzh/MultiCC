#!/usr/bin/env python3
"""ADB bridge for Genymotion / Android E2E testing.

Handles adb binary discovery, device preflight, touch device auto-detection,
host-device clock synchronization, graceful screenrecord capture, gfxinfo
collection, logcat streaming, and port forwarding.
"""

from __future__ import annotations

import os
import re
import shutil
import subprocess
import time
from dataclasses import asdict, dataclass
from pathlib import Path


DEFAULT_ADB_CANDIDATES = (
    "/Applications/Genymotion.app/Contents/MacOS/tools/adb",
    str(Path.home() / "Library/Android/sdk/platform-tools/adb"),
    "/opt/homebrew/bin/adb",
    "/usr/local/bin/adb",
)


def find_adb(explicit: str | None = None) -> str:
    if explicit and os.path.isfile(explicit) and os.access(explicit, os.X_OK):
        return explicit
    env_adb = os.environ.get("ADB")
    if env_adb and os.path.isfile(env_adb) and os.access(env_adb, os.X_OK):
        return env_adb
    which_adb = shutil.which("adb")
    if which_adb:
        return which_adb
    for cand in DEFAULT_ADB_CANDIDATES:
        if os.path.isfile(cand) and os.access(cand, os.X_OK):
            return cand
    raise FileNotFoundError("adb binary not found; pass --adb or install Genymotion/Android SDK")


@dataclass
class TouchDeviceInfo:
    path: str
    name: str
    max_x: int
    max_y: int
    protocol: str  # "A" or "B"
    is_64bit: bool

    def to_dict(self) -> dict:
        return asdict(self)


@dataclass
class DeviceInfo:
    serial: str
    adb_bin: str
    arch: str
    is_64bit: bool
    is_root: bool
    screen_width: int
    screen_height: int
    density: int
    touch: TouchDeviceInfo

    def to_dict(self) -> dict:
        d = asdict(self)
        d["touch"] = self.touch.to_dict()
        return d


class AdbClient:
    def __init__(self, adb_bin: str | None = None, serial: str | None = None):
        self.adb_bin = find_adb(adb_bin)
        self.serial = serial

    def _base_cmd(self) -> list[str]:
        cmd = [self.adb_bin]
        if self.serial:
            cmd += ["-s", self.serial]
        return cmd

    def run(self, args: list[str], check: bool = True, timeout: float = 30.0) -> subprocess.CompletedProcess:
        return subprocess.run(
            self._base_cmd() + args,
            text=True,
            capture_output=True,
            check=check,
            timeout=timeout,
        )

    def shell(self, command: str, check: bool = False, timeout: float = 30.0) -> subprocess.CompletedProcess:
        return self.run(["shell", command], check=check, timeout=timeout)

    def pick_device(self) -> str:
        res = subprocess.run([self.adb_bin, "devices"], text=True, capture_output=True, check=True)
        online = []
        for line in res.stdout.splitlines()[1:]:
            parts = line.strip().split()
            if len(parts) >= 2 and parts[1] == "device":
                online.append(parts[0])
        if not online:
            raise RuntimeError("No online adb devices found. Start Genymotion first.")
        if self.serial:
            if self.serial not in online:
                raise RuntimeError(f"Requested serial '{self.serial}' not online. Found: {online}")
            return self.serial
        self.serial = online[0]
        return self.serial

    def inspect_device(self) -> DeviceInfo:
        serial = self.pick_device()
        uname = self.shell("uname -m", check=True).stdout.strip()
        is_64bit = ("64" in uname)
        uid_out = self.shell("id", check=True).stdout.strip()
        is_root = "uid=0(" in uid_out

        size_out = self.shell("wm size", check=True).stdout
        m_size = re.search(r"Override size:\s*(\d+)x(\d+)", size_out) or re.search(
            r"Physical size:\s*(\d+)x(\d+)", size_out
        )
        screen_w, screen_h = (int(m_size.group(1)), int(m_size.group(2))) if m_size else (1080, 1920)

        dens_out = self.shell("wm density", check=True).stdout
        m_dens = re.search(r"Override density:\s*(\d+)", dens_out) or re.search(
            r"Physical density:\s*(\d+)", dens_out
        )
        density = int(m_dens.group(1)) if m_dens else 320

        touch = self.detect_touch_device(is_64bit=is_64bit, fallback_w=screen_w, fallback_h=screen_h)
        return DeviceInfo(
            serial=serial,
            adb_bin=self.adb_bin,
            arch=uname,
            is_64bit=is_64bit,
            is_root=is_root,
            screen_width=screen_w,
            screen_height=screen_h,
            density=density,
            touch=touch,
        )

    def detect_touch_device(self, is_64bit: bool, fallback_w: int, fallback_h: int) -> TouchDeviceInfo:
        raw = self.shell("getevent -lp", check=True).stdout
        blocks = re.split(r"(?=^add device \d+:)", raw, flags=re.MULTILINE)
        for blk in blocks:
            if "ABS_MT_POSITION_X" not in blk or "ABS_MT_POSITION_Y" not in blk:
                continue
            m_path = re.search(r"add device \d+:\s*(\S+)", blk)
            m_name = re.search(r'name:\s*"([^"]+)"', blk)
            m_x = re.search(r"ABS_MT_POSITION_X[^\n]*max\s+(\d+)", blk)
            m_y = re.search(r"ABS_MT_POSITION_Y[^\n]*max\s+(\d+)", blk)
            protocol = "B" if "ABS_MT_SLOT" in blk else "A"
            return TouchDeviceInfo(
                path=m_path.group(1) if m_path else "/dev/input/event2",
                name=m_name.group(1) if m_name else "unknown",
                max_x=int(m_x.group(1)) if m_x else (fallback_w - 1),
                max_y=int(m_y.group(1)) if m_y else (fallback_h - 1),
                protocol=protocol,
                is_64bit=is_64bit,
            )
        return TouchDeviceInfo(
            path="/dev/input/event2",
            name="fallback",
            max_x=fallback_w - 1,
            max_y=fallback_h - 1,
            protocol="A",
            is_64bit=is_64bit,
        )

    def sync_clock(self, samples: int = 5) -> dict:
        """Estimate hostEpochMs - deviceEpochMs using minimum-RTT probe."""
        best = None
        all_samples = []
        for _ in range(max(1, samples)):
            t0 = time.time() * 1000.0
            res = self.shell("date +%s%3N", check=True)
            t1 = time.time() * 1000.0
            raw = res.stdout.strip()
            # Busybox/toybox date may not support %3N on some builds; fallback to seconds
            if raw.isdigit() and len(raw) >= 12:
                dev_ms = float(raw)
            else:
                sec = self.shell("date +%s", check=True).stdout.strip()
                dev_ms = float(sec) * 1000.0
            rtt = t1 - t0
            offset = (t0 + t1) / 2.0 - dev_ms
            item = {"rttMs": round(rtt, 2), "offsetMs": round(offset, 2), "hostMidMs": round((t0 + t1) / 2.0, 2), "devMs": dev_ms}
            all_samples.append(item)
            if best is None or rtt < best["rttMs"]:
                best = item
        return {
            "offsetMs": best["offsetMs"],
            "uncertaintyMs": round(best["rttMs"] / 2.0, 2),
            "minRttMs": best["rttMs"],
            "samples": all_samples,
        }

    def reverse(self, remote_port: int, local_port: int):
        self.run(["reverse", f"tcp:{remote_port}", f"tcp:{local_port}"], check=True)

    def remove_reverse(self, remote_port: int):
        self.run(["reverse", "--remove", f"tcp:{remote_port}"], check=False)

    def list_packages(self, grep: str = "") -> list[str]:
        out = self.shell("pm list packages", check=True).stdout
        pkgs = [line.split(":", 1)[1].strip() for line in out.splitlines() if line.startswith("package:")]
        if grep:
            pkgs = [p for p in pkgs if grep.lower() in p.lower()]
        return pkgs

    def start_screenrecord(
        self,
        remote_path: str = "/data/local/tmp/multicc_e2e.mp4",
        bitrate: int = 4_000_000,
        time_limit: int = 120,
    ) -> subprocess.Popen:
        self.shell(f"rm -f {remote_path}", check=False)
        cmd = self._base_cmd() + [
            "shell",
            f"screenrecord --bit-rate {bitrate} --time-limit {time_limit} {remote_path}",
        ]
        return subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def stop_and_pull_screenrecord(
        self,
        proc: subprocess.Popen,
        remote_path: str,
        local_path: Path,
    ) -> Path:
        # Send SIGINT inside the device so screenrecord finalizes the MP4 moov atom cleanly.
        self.shell("pkill -INT screenrecord 2>/dev/null || killall -2 screenrecord 2>/dev/null || true", check=False)
        try:
            proc.wait(timeout=8)
        except subprocess.TimeoutExpired:
            proc.terminate()
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                proc.kill()
        # Brief settle for filesystem flush before adb pull
        time.sleep(0.4)
        local_path.parent.mkdir(parents=True, exist_ok=True)
        self.run(["pull", remote_path, str(local_path)], check=True, timeout=60.0)
        self.shell(f"rm -f {remote_path}", check=False)
        return local_path

    def reset_gfxinfo(self, package_name: str):
        if package_name:
            self.shell(f"dumpsys gfxinfo {package_name} reset", check=False)

    def collect_gfxinfo(self, package_name: str) -> dict:
        if not package_name:
            return {}
        out = self.shell(f"dumpsys gfxinfo {package_name}", check=False).stdout
        parsed: dict[str, object] = {"package": package_name}
        patterns = {
            "totalFrames": r"Total frames rendered:\s*(\d+)",
            "jankyFrames": r"Janky frames:\s*(\d+)",
            "jankyPct": r"Janky frames:\s*\d+\s*\(([\d.]+)%\)",
            "p50Ms": r"50th percentile:\s*(\d+)ms",
            "p90Ms": r"90th percentile:\s*(\d+)ms",
            "p95Ms": r"95th percentile:\s*(\d+)ms",
            "p99Ms": r"99th percentile:\s*(\d+)ms",
        }
        for key, pat in patterns.items():
            m = re.search(pat, out)
            if m:
                parsed[key] = float(m.group(1)) if key == "jankyPct" else int(m.group(1))
        return parsed

    def clear_logcat(self):
        self.run(["logcat", "-c"], check=False)

    def start_logcat_capture(self, out_path: Path) -> tuple[subprocess.Popen, object]:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        fh = open(out_path, "w", encoding="utf-8", buffering=1)
        proc = subprocess.Popen(
            self._base_cmd() + ["logcat", "-v", "epoch"],
            stdout=fh,
            stderr=subprocess.DEVNULL,
            text=True,
        )
        return proc, fh

    def screencap(self, local_path: Path) -> Path:
        local_path.parent.mkdir(parents=True, exist_ok=True)
        res = subprocess.run(
            self._base_cmd() + ["exec-out", "screencap", "-p"],
            capture_output=True,
            check=True,
            timeout=15.0,
        )
        local_path.write_bytes(res.stdout)
        return local_path
