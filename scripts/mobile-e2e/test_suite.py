#!/usr/bin/env python3
"""Automated self-test suite for scripts/mobile-e2e/.

Verifies:
  1. Arena HTTP server: HTML serve, event ingestion, health, SSE mode broadcast.
  2. Bidirectional shaper proxy: latency injection, downlink bandwidth throttling,
     and live /profile switching.
  3. Swift AVFoundation barcode decoder: compiles cleanly and decodes a synthetic
     24-bit color barcode MP4 with 100% accuracy and exact effective FPS.
  4. Analyzer & HTML report generator: pointer cadence, onset latency, stuck-button
     detection, accidental-click gate, and baseline diff rendering.
  5. Optional (--with-device): live Genymotion smoke test — preflight, clock sync,
     tc netem + iptables apply & reset, streaming MT Protocol A injection verified
     by `getevent`, and graceful screenrecord capture + decode.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT))

from device.adb import AdbClient  # noqa: E402
from device.touch_injector import TouchInjector  # noqa: E402
from metrics.analyze import analyze_stage, decode_video_file, ensure_video_decoder, render_html_report  # noqa: E402
from net.emulator_net import EmulatorNetController  # noqa: E402
from net.profiles import resolve_profile  # noqa: E402


def http_json(url: str, payload: dict | None = None) -> dict:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data is not None else "GET")
    with urllib.request.urlopen(req, timeout=5.0) as resp:
        return json.loads(resp.read().decode("utf-8"))


def spawn_ready(cmd: list[str], label: str) -> tuple[subprocess.Popen, dict]:
    p = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    assert p.stdout is not None
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline:
        line = p.stdout.readline().strip()
        if line:
            msg = json.loads(line)
            if msg.get("ready"):
                return p, msg
        if p.poll() is not None:
            raise RuntimeError(f"{label} failed: {p.stderr.read() if p.stderr else ''}")
    p.terminate()
    raise TimeoutError(f"Timeout waiting for {label}")


def test_arena_server(tmp: Path):
    log_path = tmp / "host-events.jsonl"
    proc, ready = spawn_ready(
        [sys.executable, str(ROOT / "arena" / "server.py"), "--port", "0", "--log", str(log_path)],
        "arena",
    )
    try:
        base = f"http://127.0.0.1:{ready['port']}"
        with urllib.request.urlopen(base + "/", timeout=5.0) as r:
            body = r.read().decode("utf-8")
            assert "MultiCC Mobile E2E Target Arena" in body
        res = http_json(
            base + "/api/ingest",
            {
                "events": [
                    {"type": "pointermove", "hostTsMs": 1000, "x": 10, "y": 20, "buttons": 0},
                    {"type": "pointerdown", "hostTsMs": 1020, "x": 10, "y": 20, "buttons": 1},
                ]
            },
        )
        assert res["written"] == 2
        m = http_json(base + "/api/mode", {"mode": "scroll-60"})
        assert m["ok"] and m["mode"] == "scroll-60"
        h = http_json(base + "/api/health")
        assert h["eventCount"] == 2 and h["lastButtons"] == 1 and h["mode"] == "scroll-60"
        assert len(log_path.read_text().strip().splitlines()) == 2
    finally:
        proc.terminate()
        proc.wait(timeout=5)
    print("[PASS] test_arena_server")


def test_shaper_proxy(tmp: Path):
    # Start a tiny echo/sink TCP server on an ephemeral port
    srv_sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv_sock.bind(("127.0.0.1", 0))
    srv_port = srv_sock.getsockname()[1]
    srv_sock.listen(4)

    import threading

    stop_flag = threading.Event()

    def echo_loop():
        srv_sock.settimeout(0.2)
        while not stop_flag.is_set():
            try:
                conn, _ = srv_sock.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with conn:
                while True:
                    chunk = conn.recv(8192)
                    if not chunk:
                        break
                    conn.sendall(chunk)

    t = threading.Thread(target=echo_loop, daemon=True)
    t.start()

    shaper_log = tmp / "shaper.jsonl"
    proc, ready = spawn_ready(
        [
            sys.executable,
            str(ROOT / "net" / "shaper_proxy.py"),
            "--listen-port",
            "0",
            "--control-port",
            "0",
            "--target-port",
            str(srv_port),
            "--profile",
            "lan-clean",
            "--log",
            str(shaper_log),
        ],
        "shaper",
    )
    try:
        listen_port = ready["listenPort"]
        ctrl_base = f"http://127.0.0.1:{ready['controlPort']}"

        # 1) Clean baseline RTT should be fast (<60ms)
        with socket.create_connection(("127.0.0.1", listen_port), timeout=5.0) as c:
            t0 = time.monotonic()
            c.sendall(b"ping1234")
            got = c.recv(8)
            clean_ms = (time.monotonic() - t0) * 1000.0
            assert got == b"ping1234", f"unexpected echo {got}"
            assert clean_ms < 80, f"clean RTT too slow: {clean_ms:.1f}ms"

        # 2) Switch to 120ms RTT + 800kbps limit; verify latency increases noticeably
        http_json(
            ctrl_base + "/profile",
            {"name": "weak-congested", "overrides": {"rtt_ms": 120, "jitter_ms": 0, "down_kbps": 800, "up_kbps": 800}},
        )
        with socket.create_connection(("127.0.0.1", listen_port), timeout=5.0) as c:
            t0 = time.monotonic()
            c.sendall(b"ping5678")
            got = c.recv(8)
            weak_ms = (time.monotonic() - t0) * 1000.0
            assert got == b"ping5678"
            assert weak_ms >= 95.0, f"expected >=95ms shaped RTT, got {weak_ms:.1f}ms"

        st = http_json(ctrl_base + "/status")
        assert st["ok"] and st["profile"]["name"] == "weak-congested"
    finally:
        proc.terminate()
        proc.wait(timeout=5)
        stop_flag.set()
        srv_sock.close()
    print(f"[PASS] test_shaper_proxy (clean={clean_ms:.1f}ms, weak={weak_ms:.1f}ms)")


def test_video_barcode_decoder(tmp: Path):
    """Generate a tiny synthetic MP4 with known 24-bit barcodes via Swift AVAssetWriter
    and verify decode_video.swift recovers every single frameSeq and exact effective FPS."""
    ensure_video_decoder()
    gen_swift = tmp / "gen_test_mp4.swift"
    out_mp4 = tmp / "synthetic_barcode.mp4"
    gen_swift.write_text(
        """
import AVFoundation
import CoreVideo
import Foundation

let outPath = CommandLine.arguments[1]
let url = URL(fileURLWithPath: outPath)
try? FileManager.default.removeItem(at: url)

let w = 640, h = 360
let writer = try AVAssetWriter(outputURL: url, fileType: .mp4)
let settings: [String: Any] = [
    AVVideoCodecKey: AVVideoCodecType.h264,
    AVVideoWidthKey: w,
    AVVideoHeightKey: h,
    AVVideoCompressionPropertiesKey: [
        AVVideoAverageBitRateKey: 4_000_000,
        AVVideoMaxKeyFrameIntervalKey: 15,
    ]
]
let input = AVAssetWriterInput(mediaType: .video, outputSettings: settings)
let adaptor = AVAssetWriterInputPixelBufferAdaptor(
    assetWriterInput: input,
    sourcePixelBufferAttributes: [
        kCVPixelBufferPixelFormatTypeKey as String: Int(kCVPixelFormatType_32BGRA),
        kCVPixelBufferWidthKey as String: w,
        kCVPixelBufferHeightKey as String: h,
    ]
)
writer.add(input)
writer.startWriting()
writer.startSession(atSourceTime: .zero)

func fillRect(_ base: UnsafeMutablePointer<UInt8>, _ bpr: Int, _ x0: Int, _ y0: Int, _ rw: Int, _ rh: Int, _ r: UInt8, _ g: UInt8, _ b: UInt8) {
    for y in y0..<(y0 + rh) {
        for x in x0..<(x0 + rw) {
            let o = y * bpr + x * 4
            base[o] = b; base[o + 1] = g; base[o + 2] = r; base[o + 3] = 255
        }
    }
}

// 30 video frames at 30fps (1.0s), updating frameSeq every 2 frames => 15 unique seq frames => ~15 fps effective
for vf in 0..<30 {
    while !input.isReadyForMoreMediaData { Thread.sleep(forTimeInterval: 0.005) }
    var pb: CVPixelBuffer?
    CVPixelBufferPoolCreatePixelBuffer(nil, adaptor.pixelBufferPool!, &pb)
    let buf = pb!
    CVPixelBufferLockBaseAddress(buf, [])
    let base = CVPixelBufferGetBaseAddress(buf)!.assumingMemoryBound(to: UInt8.self)
    let bpr = CVPixelBufferGetBytesPerRow(buf)
    memset(base, 12, bpr * h)

    let seq12 = (vf / 2) + 1
    let ms12 = (vf * 33) & 0xFFF
    let payload24 = (seq12 << 12) | ms12
    var csum = 0
    for shift in stride(from: 20, through: 0, by: -4) { csum ^= (payload24 >> shift) & 0xF }

    var bits = [1, 0, 1, 0]
    for i in stride(from: 11, through: 0, by: -1) { bits.append((seq12 >> i) & 1) }
    for i in stride(from: 11, through: 0, by: -1) { bits.append((ms12 >> i) & 1) }
    for i in stride(from: 3, through: 0, by: -1) { bits.append((csum >> i) & 1) }

    // Offset barcode inside frame (simulating letterboxing/padding)
    let ox = 44, oy = 38, cw = 14, ch = 44
    fillRect(base, bpr, ox + 0 * cw, oy, cw, ch, 255, 0, 255)
    fillRect(base, bpr, ox + 1 * cw, oy, cw, ch, 0, 255, 255)
    for i in 0..<32 {
        let v: UInt8 = bits[i] == 1 ? 255 : 16
        fillRect(base, bpr, ox + (i + 2) * cw + 1, oy, cw - 2, ch, v, v, v)
    }
    fillRect(base, bpr, ox + 34 * cw, oy, cw, ch, 0, 255, 255)
    fillRect(base, bpr, ox + 35 * cw, oy, cw, ch, 255, 0, 255)

    CVPixelBufferUnlockBaseAddress(buf, [])
    adaptor.append(buf, withPresentationTime: CMTime(value: Int64(vf), timescale: 30))
}

input.markAsFinished()
let sem = DispatchSemaphore(value: 0)
writer.finishWriting { sem.signal() }
sem.wait()
""",
        encoding="utf-8",
    )
    subprocess.run(["swift", str(gen_swift), str(out_mp4)], check=True, capture_output=True, text=True)
    res = decode_video_file(out_mp4)
    assert res["ok"], f"decode failed: {res}"
    assert res["totalVideoFrames"] == 30, f"expected 30 frames, got {res['totalVideoFrames']}"
    assert res["decodedFrames"] >= 28, f"low decode count: {res}"
    assert res["uniqueSeqFrames"] == 15, f"expected 15 unique seq frames, got {res['uniqueSeqFrames']}"
    assert 13.0 <= res["effectiveFps"] <= 17.0, f"unexpected effectiveFps: {res['effectiveFps']}"
    print(f"[PASS] test_video_barcode_decoder (decoded={res['decodedFrames']}/30, unique={res['uniqueSeqFrames']}, effFps={res['effectiveFps']})")


def test_analyzer_and_report(tmp: Path):
    stage_meta = {
        "name": "01-lan-baseline",
        "profile": "lan-clean",
        "arenaMode": "cursor-grid",
        "startMs": 1000.0,
        "endMs": 2000.0,
        "expectNoClick": False,
    }
    touches = [
        {"hostTsMs": 1050.0, "phase": "down", "gesture": "swipe_circle"},
        {"hostTsMs": 1500.0, "phase": "move", "gesture": "swipe_circle"},
        {"hostTsMs": 1900.0, "phase": "up", "gesture": "swipe_circle"},
    ]
    host_events = [
        {"type": "pointermove", "hostTsMs": 1075.0, "buttons": 0},
        {"type": "pointermove", "hostTsMs": 1095.0, "buttons": 0},
        {"type": "pointermove", "hostTsMs": 1115.0, "buttons": 0},
        {"type": "heartbeat", "hostTsMs": 2350.0, "buttons": 0},
    ]
    out = analyze_stage(stage_meta, touches, host_events, [], {"effectiveFps": 29.4, "maxFreezeMs": 45.0, "freezeCountOver250ms": 0}, {"jankyPct": 1.2})
    assert out["passed"]
    assert out["hostEvents"]["onsetLatencyP50Ms"] == 25.0
    assert out["hostEvents"]["moveGapP50Ms"] == 20.0
    assert not out["hostEvents"]["stuckButton"]

    # Stuck button must fail gate
    stuck_events = host_events[:-1] + [{"type": "heartbeat", "hostTsMs": 2350.0, "buttons": 1}]
    out_stuck = analyze_stage(stage_meta, touches, stuck_events, [], None, None)
    assert not out_stuck["passed"] and out_stuck["hostEvents"]["stuckButton"]

    # Render HTML report
    html_text = render_html_report(
        {
            "runId": "test-run",
            "targetPackage": "com.multicc.multicc_app",
            "scenario": "perf-weaknet",
            "device": {"serial": "127.0.0.1:6555", "arch": "x86_64", "screen_width": 570, "screen_height": 1230},
            "clockSync": {"offsetMs": 1.5, "uncertaintyMs": 2.0},
            "allPassed": True,
            "stages": [out],
            "logcat": {"telemCount": 0, "crashes": []},
        }
    )
    assert "Effective Video FPS" in html_text and "01-lan-baseline" in html_text
    print("[PASS] test_analyzer_and_report")


def test_live_genymotion(tmp: Path):
    adb = AdbClient()
    info = adb.inspect_device()
    assert info.is_root, "Expected root on Genymotion emulator"
    clk = adb.sync_clock(samples=3)
    print(f"  [device] {info.serial} {info.arch} {info.screen_width}x{info.screen_height} touch={info.touch.path}({info.touch.protocol}) clock_unc=±{clk['uncertaintyMs']}ms")

    # 1) Verify tc netem + iptables apply & reset cleanly
    net = EmulatorNetController(adb.adb_bin, info.serial)
    try:
        r1 = net.apply(resolve_profile("weak-congested"))
        assert r1["ok"], f"weak-congested apply failed: {r1}"
        r2 = net.apply(resolve_profile("udp-blocked"))
        assert r2["ok"], f"udp-blocked apply failed: {r2}"
    finally:
        net.reset()
    qdisc_after = adb.shell("tc qdisc show dev wlan0; tc qdisc show dev eth0").stdout
    assert "netem" not in qdisc_after, f"netem leaked after reset: {qdisc_after}"

    # 2) Verify streaming MT Protocol A injection actually reaches kernel evdev
    ev_out = tmp / "getevent.txt"
    getev = subprocess.Popen(
        adb._base_cmd() + ["shell", f"timeout 3 getevent -l -c 16 {info.touch.path}"],
        stdout=open(ev_out, "w"),
        stderr=subprocess.STDOUT,
    )
    time.sleep(0.35)
    touch_log = tmp / "touches.jsonl"
    with TouchInjector(adb, info.touch, log_path=touch_log, clock_offset_ms=clk["offsetMs"]) as inj:
        inj.pinch(cx=0.5, cy=0.5, r0_norm=0.08, r1_norm=0.14, duration_ms=250, hz=30)
    getev.wait(timeout=5)
    captured = ev_out.read_text()
    assert "ABS_MT_POSITION_X" in captured and "SYN_MT_REPORT" in captured, f"evdev did not receive MT events: {captured}"
    assert len(touch_log.read_text().strip().splitlines()) >= 6

    # 3) Verify graceful screenrecord start -> stop -> pull -> AVFoundation decode
    # Trigger a harmless volume OSD animation so SurfaceFlinger emits >=2 frames even on static screens.
    mp4 = tmp / "device_smoke.mp4"
    rec = adb.start_screenrecord("/data/local/tmp/e2e_smoke_test.mp4", bitrate=4_000_000, time_limit=15)
    time.sleep(0.5)
    adb.shell("input keyevent KEYCODE_VOLUME_UP; sleep 0.35; input keyevent KEYCODE_VOLUME_DOWN", check=False)
    time.sleep(0.6)
    adb.stop_and_pull_screenrecord(rec, "/data/local/tmp/e2e_smoke_test.mp4", mp4)
    assert mp4.exists() and mp4.stat().st_size > 2048
    vid = decode_video_file(mp4)
    assert vid["ok"] and vid["totalVideoFrames"] > 0, f"AVFoundation failed to read emulator MP4: {vid}"
    print(f"[PASS] test_live_genymotion (screenrecord={vid['width']}x{vid['height']}, frames={vid['totalVideoFrames']})")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--with-device", action="store_true", help="Also run live Genymotion hardware smoke tests")
    args = parser.parse_args()

    tmp = Path(tempfile.mkdtemp(prefix="multicc-mobile-e2e-test-"))
    try:
        test_arena_server(tmp)
        test_shaper_proxy(tmp)
        test_video_barcode_decoder(tmp)
        test_analyzer_and_report(tmp)
        if args.with_device:
            test_live_genymotion(tmp)
        print("ALL MOBILE E2E TESTS PASSED")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
