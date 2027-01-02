#!/usr/bin/env python3
"""Emulator-side network impairment via tc netem and iptables (root required).

Verified on Genymotion Android 11 x86_64:
  - `tc qdisc replace dev <if> root netem delay <ms> <jitter> loss <pct>% rate <kbps>kbit`
    is supported natively (whereas `tc tbf` is not compiled into the kernel).
  - `iptables` is available to block UDP (forcing WebRTC P2P -> WS relay fallback)
    or simulate full link blackout.

All iptables rules use a dedicated comment tag so cleanup() is strictly scoped
and idempotent.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
from net.profiles import NetProfile, resolve_profile  # noqa: E402


IPTABLES_CHAIN = "MULTICC_E2E_NET"
# Genymotion routes its virtual GPU (local_opengl:22468), ADB (5555), and internal
# control bus (redis:6379) over eth0 (10.0.2.0/24). Never shape/block eth0 or the
# emulator display pipeline itself will stall! Only impair guest data ifaces.
DATA_IFACES = ("wlan0", "radio0")
ALL_CLEANUP_IFACES = ("eth0", "wlan0", "radio0")


class EmulatorNetController:
    def __init__(self, adb_bin: str, serial: str | None = None, ifaces: tuple[str, ...] = DATA_IFACES):
        self.adb_bin = adb_bin
        self.serial = serial
        self.ifaces = ifaces

    def _adb_shell(self, cmd: str, check: bool = False) -> subprocess.CompletedProcess:
        argv = [self.adb_bin]
        if self.serial:
            argv += ["-s", self.serial]
        argv += ["shell", cmd]
        return subprocess.run(argv, text=True, capture_output=True, check=check)

    def detect_active_ifaces(self) -> list[str]:
        res = self._adb_shell("ip -o link show up")
        found = []
        for iface in self.ifaces:
            if f": {iface}:" in res.stdout:
                found.append(iface)
        return found

    def reset(self) -> dict:
        """Idempotently remove all tc netem qdiscs and our dedicated iptables chain."""
        cleared_ifaces = []
        for iface in ALL_CLEANUP_IFACES:
            r = self._adb_shell(f"tc qdisc del dev {iface} root 2>/dev/null || true")
            if r.returncode == 0:
                cleared_ifaces.append(iface)

        # Unhook and delete our dedicated chain from OUTPUT and INPUT
        cleanup_cmd = (
            f"iptables -D OUTPUT -j {IPTABLES_CHAIN} 2>/dev/null || true; "
            f"iptables -D INPUT -j {IPTABLES_CHAIN} 2>/dev/null || true; "
            f"iptables -F {IPTABLES_CHAIN} 2>/dev/null || true; "
            f"iptables -X {IPTABLES_CHAIN} 2>/dev/null || true"
        )
        self._adb_shell(cleanup_cmd)
        return {"ok": True, "clearedIfaces": cleared_ifaces}

    def apply(self, profile: NetProfile) -> dict:
        """Apply a NetProfile to emulator interfaces."""
        self.reset()
        active = self.detect_active_ifaces()
        applied_cmds = []

        # 1. iptables rules for blackout or UDP blocking (always exempt loopback & ADB 5555)
        if profile.blackout or profile.block_udp:
            setup_cmds = [
                f"iptables -N {IPTABLES_CHAIN} 2>/dev/null || iptables -F {IPTABLES_CHAIN}",
                # Never break ADB, loopback, or Genymotion host-mgmt/OpenGL bus on eth0 (10.0.2.0/24)
                f"iptables -A {IPTABLES_CHAIN} -i lo -j RETURN",
                f"iptables -A {IPTABLES_CHAIN} -o lo -j RETURN",
                f"iptables -A {IPTABLES_CHAIN} -i eth0 -j RETURN",
                f"iptables -A {IPTABLES_CHAIN} -o eth0 -j RETURN",
                f"iptables -A {IPTABLES_CHAIN} -p tcp --sport 5555 -j RETURN",
                f"iptables -A {IPTABLES_CHAIN} -p tcp --dport 5555 -j RETURN",
            ]
            if profile.blackout:
                setup_cmds.append(f"iptables -A {IPTABLES_CHAIN} -j DROP")
            elif profile.block_udp:
                # Allow DNS (53) so hostnames still resolve while WebRTC/ICE UDP is blocked
                setup_cmds.append(f"iptables -A {IPTABLES_CHAIN} -p udp --dport 53 -j RETURN")
                setup_cmds.append(f"iptables -A {IPTABLES_CHAIN} -p udp --sport 53 -j RETURN")
                setup_cmds.append(f"iptables -A {IPTABLES_CHAIN} -p udp -j DROP")
            setup_cmds += [
                f"iptables -I OUTPUT 1 -j {IPTABLES_CHAIN}",
                f"iptables -I INPUT 1 -j {IPTABLES_CHAIN}",
            ]
            full_cmd = " && ".join(setup_cmds)
            r = self._adb_shell(full_cmd)
            applied_cmds.append({"cmd": full_cmd, "rc": r.returncode, "err": r.stderr.strip()})

        # 2. tc netem impairment (delay/jitter/loss/rate)
        if not profile.blackout and (
            profile.rtt_ms > 0 or profile.jitter_ms > 0 or profile.loss_pct > 0 or profile.up_kbps > 0
        ):
            netem_parts = ["netem"]
            if profile.rtt_ms > 0 or profile.jitter_ms > 0:
                netem_parts.append(f"delay {profile.rtt_ms}ms")
                if profile.jitter_ms > 0:
                    netem_parts.append(f"{profile.jitter_ms}ms distribution normal")
            if profile.loss_pct > 0:
                netem_parts.append(f"loss {profile.loss_pct}%")
            # Emulator egress rate limit (useful when traffic bypasses host shaper, e.g. P2P/external)
            limit_kbps = profile.up_kbps or profile.down_kbps
            if limit_kbps > 0:
                netem_parts.append(f"rate {limit_kbps}kbit")
            netem_spec = " ".join(netem_parts)

            for iface in active:
                cmd = f"tc qdisc replace dev {iface} root {netem_spec}"
                r = self._adb_shell(cmd)
                # Fallback if kernel lacks normal distribution table
                if r.returncode != 0 and "distribution normal" in cmd:
                    cmd = cmd.replace(" distribution normal", "")
                    r = self._adb_shell(cmd)
                applied_cmds.append({"iface": iface, "cmd": cmd, "rc": r.returncode, "err": r.stderr.strip()})

        return {
            "ok": all(c.get("rc", 0) == 0 for c in applied_cmds),
            "profile": profile.name,
            "activeIfaces": active,
            "applied": applied_cmds,
        }


def main():
    parser = argparse.ArgumentParser(description="Control Genymotion emulator network rules")
    parser.add_argument("--adb", default="/Applications/Genymotion.app/Contents/MacOS/tools/adb")
    parser.add_argument("--serial", default=None)
    sub = parser.add_subparsers(dest="action", required=True)
    p_apply = sub.add_parser("apply")
    p_apply.add_argument("profile")
    sub.add_parser("reset")
    args = parser.parse_args()

    ctrl = EmulatorNetController(args.adb, args.serial)
    if args.action == "reset":
        print(json.dumps(ctrl.reset(), indent=2))
    else:
        prof = resolve_profile(args.profile)
        print(json.dumps(ctrl.apply(prof), indent=2))


if __name__ == "__main__":
    main()
