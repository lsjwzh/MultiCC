"""Shared network condition profiles for both host TCP shaper and emulator tc/iptables."""

from __future__ import annotations

from dataclasses import asdict, dataclass


@dataclass(frozen=True)
class NetProfile:
    name: str
    description: str
    # Round-trip latency and jitter (ms). Shaper splits half down / half up;
    # tc netem applies on emulator egress (affecting RTT end-to-end).
    rtt_ms: int = 0
    jitter_ms: int = 0
    loss_pct: float = 0.0
    # Bandwidth limits (kbps). 0 means unlimited.
    down_kbps: int = 0
    up_kbps: int = 0
    # Optional flags
    block_udp: bool = False
    blackout: bool = False

    def to_dict(self) -> dict:
        return asdict(self)


PROFILES: dict[str, NetProfile] = {
    "lan-clean": NetProfile(
        name="lan-clean",
        description="Clean LAN baseline (0ms delay, unlimited bandwidth)",
        rtt_ms=0,
        jitter_ms=0,
        loss_pct=0.0,
        down_kbps=0,
        up_kbps=0,
    ),
    "4g-normal": NetProfile(
        name="4g-normal",
        description="Typical 4G/cellular (40ms RTT, ±10ms jitter, 0.5% loss, 8Mbps down / 3Mbps up)",
        rtt_ms=40,
        jitter_ms=10,
        loss_pct=0.5,
        down_kbps=8000,
        up_kbps=3000,
    ),
    "weak-congested": NetProfile(
        name="weak-congested",
        description="Weak congested link (120ms RTT, ±35ms jitter, 3% loss, 1.5Mbps down / 600kbps up)",
        rtt_ms=120,
        jitter_ms=35,
        loss_pct=3.0,
        down_kbps=1500,
        up_kbps=600,
    ),
    "severe-congested": NetProfile(
        name="severe-congested",
        description="Severe weak link (220ms RTT, ±60ms jitter, 5% loss, 600kbps down / 300kbps up)",
        rtt_ms=220,
        jitter_ms=60,
        loss_pct=5.0,
        down_kbps=600,
        up_kbps=300,
    ),
    "udp-blocked": NetProfile(
        name="udp-blocked",
        description="UDP blocked (forces WebRTC P2P fallback to WebSocket relay)",
        rtt_ms=30,
        jitter_ms=5,
        loss_pct=0.0,
        down_kbps=6000,
        up_kbps=2000,
        block_udp=True,
    ),
    "blackout": NetProfile(
        name="blackout",
        description="Total link blackout (all packets stalled/dropped until restored)",
        rtt_ms=0,
        jitter_ms=0,
        loss_pct=100.0,
        down_kbps=0,
        up_kbps=0,
        blackout=True,
    ),
}


def resolve_profile(name: str, overrides: dict | None = None) -> NetProfile:
    base = PROFILES.get(name)
    if base is None:
        raise ValueError(f"Unknown network profile '{name}'. Available: {', '.join(PROFILES)}")
    if not overrides:
        return base
    data = base.to_dict()
    for k, v in overrides.items():
        if k in data and v is not None:
            data[k] = v
    return NetProfile(**data)
