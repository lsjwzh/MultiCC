#!/usr/bin/env python3
"""Master runner for the Genymotion / Android Mobile E2E performance & gesture test flow.

Orchestrates:
  1. Preflight device inspection + host-device clock sync
  2. Mac Target Arena HTTP server (visual 24-bit timecode barcode + pointer/selection recorder)
  3. Optional host bidirectional TCP/WS shaper proxy + adb reverse
  4. Optional emulator-side tc netem + iptables network control
  5. Streaming multi-touch gesture injection via `adb exec-in`
  6. Graceful screenrecord capture + AVFoundation barcode decoding + gfxinfo + logcat
  7. Structured summary.json + self-contained HTML report in /tmp/multicc-mobile-e2e/<run-id>/

All runtime artifacts stay in /tmp/multicc-mobile-e2e/ (never written into the Git worktree).
"""

from __future__ import annotations

import argparse
import datetime as dt
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(ROOT_DIR))

from device.adb import AdbClient  # noqa: E402
from device.touch_injector import TouchInjector  # noqa: E402
from metrics.analyze import (  # noqa: E402
    analyze_stage,
    decode_video_file,
    parse_logcat_telemetry,
    read_jsonl,
    render_html_report,
)
from net.emulator_net import EmulatorNetController  # noqa: E402
from net.profiles import resolve_profile  # noqa: E402


SCENARIOS_DIR = ROOT_DIR / "scenarios"
DEFAULT_OUT_BASE = Path("/tmp/multicc-mobile-e2e")


def http_json(url: str, payload: dict | None = None, timeout: float = 5.0) -> dict:
    data = json.dumps(payload).encode("utf-8") if payload is not None else None
    headers = {"Content-Type": "application/json"} if data is not None else {}
    req = urllib.request.Request(url, data=data, headers=headers, method="POST" if data is not None else "GET")
    with urllib.request.urlopen(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def spawn_ready_process(cmd: list[str], label: str, timeout: float = 10.0) -> tuple[subprocess.Popen, dict]:
    proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    deadline = time.monotonic() + timeout
    assert proc.stdout is not None
    while time.monotonic() < deadline:
        line = proc.stdout.readline()
        if line:
            line = line.strip()
            try:
                msg = json.loads(line)
                if msg.get("ready"):
                    return proc, msg
            except json.JSONDecodeError:
                pass
        if proc.poll() is not None:
            err = proc.stderr.read() if proc.stderr else ""
            raise RuntimeError(f"{label} exited early ({proc.returncode}): {err}")
    proc.terminate()
    raise TimeoutError(f"Timed out waiting for {label} ready line")


def load_scenario(name_or_path: str) -> dict:
    p = Path(name_or_path)
    if p.is_file():
        return json.loads(p.read_text(encoding="utf-8"))
    cand = SCENARIOS_DIR / f"{name_or_path}.json"
    if cand.is_file():
        return json.loads(cand.read_text(encoding="utf-8"))
    raise FileNotFoundError(f"Scenario not found: {name_or_path} (checked {cand})")


def execute_action(
    action: dict,
    injector: TouchInjector,
    shaper_ctrl_url: str | None,
    emu_net: EmulatorNetController | None,
    net_mode: str,
):
    atype = action["type"]
    if atype == "sleep":
        time.sleep(action.get("ms", 500) / 1000.0)
    elif atype == "tap":
        injector.tap(action["x"], action["y"], hold_ms=action.get("holdMs", 45))
    elif atype == "double_tap":
        injector.double_tap(action["x"], action["y"], gap_ms=action.get("gapMs", 110))
    elif atype == "swipe_linear":
        injector.swipe_linear(
            action["x0"],
            action["y0"],
            action["x1"],
            action["y1"],
            duration_ms=action.get("durationMs", 900),
            hz=action.get("hz", 60),
        )
    elif atype == "swipe_circle":
        injector.swipe_circle(
            cx=action.get("cx", 0.5),
            cy=action.get("cy", 0.5),
            radius_norm=action.get("radiusNorm", 0.22),
            duration_ms=action.get("durationMs", 3000),
            loops=action.get("loops", 2.0),
            hz=action.get("hz", 60),
        )
    elif atype == "long_press_drag":
        injector.long_press_drag(
            action["x0"],
            action["y0"],
            action["x1"],
            action["y1"],
            hold_ms=action.get("holdMs", 480),
            drag_ms=action.get("dragMs", 1200),
            hz=action.get("hz", 60),
            release=action.get("release", True),
        )
    elif atype == "pinch":
        injector.pinch(
            cx=action.get("cx", 0.5),
            cy=action.get("cy", 0.5),
            r0_norm=action.get("r0Norm", 0.09),
            r1_norm=action.get("r1Norm", 0.26),
            duration_ms=action.get("durationMs", 850),
            hz=action.get("hz", 60),
        )
    elif atype == "two_finger_scroll":
        injector.two_finger_scroll(
            x0=action.get("x0", 0.5),
            y0=action.get("y0", 0.65),
            x1=action.get("x1", 0.5),
            y1=action.get("y1", 0.30),
            spread_norm=action.get("spreadNorm", 0.12),
            duration_ms=action.get("durationMs", 900),
            hz=action.get("hz", 60),
        )
    elif atype == "release_all":
        injector.release_all()
    elif atype == "blackout":
        dur_ms = int(action.get("durationMs", 2500))
        if shaper_ctrl_url and net_mode in ("shaper", "both"):
            http_json(f"{shaper_ctrl_url}/blackout", {"durationMs": dur_ms})
        if emu_net and net_mode in ("emulator-tc", "both"):
            emu_net.apply(resolve_profile("blackout"))
            time.sleep(dur_ms / 1000.0)
            emu_net.reset()
        else:
            time.sleep(dur_ms / 1000.0)
    else:
        raise ValueError(f"Unsupported action type: {atype}")


def main():
    parser = argparse.ArgumentParser(description="MultiCC Genymotion Mobile E2E Benchmark Runner")
    parser.add_argument("--scenario", default="perf-weaknet", help="Scenario name in scenarios/ or path to JSON")
    parser.add_argument("--target-pkg", default="com.multicc.multicc_app", help="Android package name under test")
    parser.add_argument("--apk", default="", help="Optional APK path to install before running (ensures exact build under test)")
    parser.add_argument("--adb", default=None, help="Explicit path to adb binary")
    parser.add_argument("--serial", default=None, help="ADB device serial (auto-detects first online device)")
    parser.add_argument("--net-mode", choices=("none", "shaper", "emulator-tc", "both"), default="shaper")
    parser.add_argument("--server-host", default="127.0.0.1", help="Upstream MultiCC host for shaper proxy")
    parser.add_argument("--server-port", type=int, default=3000, help="Upstream MultiCC port for shaper proxy")
    parser.add_argument("--shaper-port", type=int, default=18080, help="Shaper listen & adb reverse port")
    parser.add_argument("--arena-port", type=int, default=0, help="Mac target arena HTTP port (0 = ephemeral to avoid stale tabs)")
    parser.add_argument("--open-arena", action="store_true", help="Open arena URL in default Mac browser")
    parser.add_argument("--no-video", action="store_true", help="Skip screenrecord capture & barcode decoding")
    parser.add_argument("--wait-ready-sec", type=float, default=0.0, help="Pause before stages so operator can connect")
    parser.add_argument("--launch-app", action="store_true", help="Force-stop and launch target-pkg MainActivity, waiting for first RS_TELEM frame")
    parser.add_argument("--connect-timeout", type=float, default=110.0, help="Timeout (s) waiting for first remote frame when --launch-app is set")
    parser.add_argument("--compare", default="", help="Optional previous summary.json baseline for diff report")
    parser.add_argument("--out-dir", default="", help="Override output directory (defaults to /tmp/multicc-mobile-e2e/<run-id>)")
    args = parser.parse_args()

    scenario = load_scenario(args.scenario)
    run_id = dt.datetime.now().strftime("%Y%m%d-%H%M%S") + "-" + scenario["name"]
    run_dir = Path(args.out_dir) if args.out_dir else (DEFAULT_OUT_BASE / run_id)
    run_dir.mkdir(parents=True, exist_ok=True)

    adb = AdbClient(adb_bin=args.adb, serial=args.serial)
    dev_info = adb.inspect_device()
    clock_sync = adb.sync_clock(samples=5)

    print(f"[preflight] device={dev_info.serial} arch={dev_info.arch} screen={dev_info.screen_width}x{dev_info.screen_height} "
          f"touch={dev_info.touch.path}(proto={dev_info.touch.protocol}, max={dev_info.touch.max_x}x{dev_info.touch.max_y}) root={dev_info.is_root}")
    print(f"[clock] offset={clock_sync['offsetMs']}ms (±{clock_sync['uncertaintyMs']}ms)")

    apk_reinstalled = False
    if args.apk:
        apk_path = Path(args.apk)
        if not apk_path.is_file():
            raise FileNotFoundError(f"APK not found: {apk_path}")
        local_sha = hashlib.sha256(apk_path.read_bytes()).hexdigest()
        # Check whether the exact same APK is already installed to avoid wiping ART/shader warm caches
        path_out = adb.shell(f"pm path {args.target_pkg}", check=False).stdout.strip()
        remote_apk = path_out.splitlines()[0].split(":", 1)[1].strip() if "package:" in path_out else ""
        remote_sha = ""
        if remote_apk:
            sha_out = adb.shell(f"sha256sum {remote_apk}", check=False).stdout.strip()
            if sha_out:
                remote_sha = sha_out.split()[0].strip()
        if remote_sha and remote_sha == local_sha:
            print(f"[apk] exact build already installed (sha256={local_sha[:12]}), keeping warm cache")
        else:
            print(f"[apk] installing {apk_path} (sha256={local_sha[:12]}) ...")
            res = adb.run(["install", "-r", "-t", str(apk_path)], check=False, timeout=120.0)
            if res.returncode != 0:
                print(f"[apk] reinstall after uninstall ({res.stderr.strip() or res.stdout.strip()})")
                adb.run(["uninstall", args.target_pkg], check=False, timeout=30.0)
                adb.run(["install", "-r", "-t", str(apk_path)], check=True, timeout=120.0)
            apk_reinstalled = True
            print("[apk] installed OK")

    emu_net = EmulatorNetController(adb.adb_bin, dev_info.serial) if dev_info.is_root else None
    procs: list[subprocess.Popen] = []
    logcat_fh = None
    reverse_ports: list[int] = []
    shaper_ctrl_url: str | None = None
    arena_url: str | None = None

    def cleanup():
        print("[cleanup] restoring emulator network & stopping helper processes...")
        if emu_net is not None:
            try:
                emu_net.reset()
            except Exception as exc:
                print(f"[cleanup] warn: emu_net.reset failed: {exc}", file=sys.stderr)
        for rp in reverse_ports:
            try:
                adb.remove_reverse(rp)
            except Exception:
                pass
        for p in reversed(procs):
            if p.poll() is None:
                try:
                    p.terminate()
                    p.wait(timeout=4)
                except Exception:
                    try:
                        p.kill()
                    except Exception:
                        pass
        if logcat_fh is not None:
            try:
                logcat_fh.close()
            except Exception:
                pass

    def handle_sig(signum, _frame):
        cleanup()
        sys.exit(128 + signum)

    signal.signal(signal.SIGINT, handle_sig)
    signal.signal(signal.SIGTERM, handle_sig)

    try:
        # 1. Start Mac Target Arena server
        arena_proc, arena_ready = spawn_ready_process(
            [
                sys.executable,
                str(ROOT_DIR / "arena" / "server.py"),
                "--port",
                str(args.arena_port),
                "--log",
                str(run_dir / "host-events.jsonl"),
                "--mode",
                "cursor-grid",
            ],
            label="arena-server",
        )
        procs.append(arena_proc)
        arena_port = arena_ready["port"]
        arena_url = f"http://127.0.0.1:{arena_port}"
        print(f"[arena] ready at {arena_ready['url']}")

        if args.open_arena:
            # Open in the existing foreground desktop browser on an ephemeral port (no first-run/profile dialog)
            subprocess.run(["open", arena_ready["url"]], check=False)
            t_arena = time.monotonic() + 10.0
            while time.monotonic() < t_arena:
                try:
                    h = http_json(f"{arena_url}/api/health")
                    if h.get("subscribers", 0) >= 1 and h.get("eventCount", 0) >= 1:
                        print(f"[arena] browser active (subscribers={h['subscribers']}, events={h['eventCount']})")
                        break
                except Exception:
                    pass
                time.sleep(0.3)

        # 2. Start optional bidirectional network shaper proxy + adb reverse
        if args.net_mode in ("shaper", "both"):
            shaper_proc, shaper_ready = spawn_ready_process(
                [
                    sys.executable,
                    str(ROOT_DIR / "net" / "shaper_proxy.py"),
                    "--listen-port",
                    str(args.shaper_port),
                    "--control-port",
                    str(args.shaper_port + 1),
                    "--target-host",
                    args.server_host,
                    "--target-port",
                    str(args.server_port),
                    "--profile",
                    "lan-clean",
                    "--log",
                    str(run_dir / "net-shaper.jsonl"),
                ],
                label="shaper-proxy",
            )
            procs.append(shaper_proc)
            shaper_ctrl_url = f"http://127.0.0.1:{shaper_ready['controlPort']}"
            adb.reverse(shaper_ready["listenPort"], shaper_ready["listenPort"])
            reverse_ports.append(shaper_ready["listenPort"])
            print(f"[shaper] proxy=127.0.0.1:{shaper_ready['listenPort']} -> {args.server_host}:{args.server_port} (adb reverse active)")

        if emu_net is not None:
            emu_net.reset()

        # 3. Clean cold-start before clearing logcat so stale RS_TELEM or fallback state cannot leak in
        if args.launch_app:
            adb.shell("input keyevent KEYCODE_WAKEUP", check=False)
            adb.shell("am broadcast -a android.intent.action.CLOSE_SYSTEM_DIALOGS", check=False)
            adb.shell(f"am force-stop {args.target_pkg}", check=False)
            time.sleep(0.8)

        adb.clear_logcat()
        logcat_path = run_dir / "logcat.txt"
        logcat_proc, logcat_fh = adb.start_logcat_capture(logcat_path)
        procs.append(logcat_proc)

        if args.launch_app:
            print(f"[app] launching {args.target_pkg}/.MainActivity ...")
            adb.shell(f"am start -n {args.target_pkg}/.MainActivity", check=True)
            # Wait until RS_TELEM reports live H.264 stream with decoded frame visible
            deadline = time.monotonic() + args.connect_timeout
            connected = False
            last_logged_mode = None
            rfb_seen_since: float | None = None
            retried_h264 = False
            while time.monotonic() < deadline:
                info = parse_logcat_telemetry(logcat_path, args.target_pkg)
                telem_list = info.get("telem", [])
                if telem_list:
                    last = telem_list[-1]
                    sig = (last.get("mode"), last.get("h264Active"), last.get("hasImage"), last.get("linkPath"), last.get("encodedWidth"))
                    if sig != last_logged_mode:
                        print(f"[app] telemetry: mode={last.get('mode')} h264={last.get('h264Active')} hasImage={last.get('hasImage')} link={last.get('linkPath')} res={last.get('encodedWidth')}x{last.get('encodedHeight')} fps={last.get('fps')}")
                        last_logged_mode = sig
                    if last.get("mode") == "live" and last.get("h264Active") and last.get("hasImage"):
                        connected = True
                        break
                    # If an initial /capabilities probe timed out on cold start and fell back to RFB,
                    # relaunch once cleanly so the H.264 benchmark exercises the H.264 pipeline.
                    if last.get("mode") == "live" and not last.get("h264Active") and last.get("hasImage"):
                        if rfb_seen_since is None:
                            rfb_seen_since = time.monotonic()
                        elif not retried_h264 and (time.monotonic() - rfb_seen_since) >= 3.0:
                            print("[app] connected in RFB fallback; relaunching once to acquire H.264 stream...")
                            retried_h264 = True
                            rfb_seen_since = None
                            adb.shell(f"am force-stop {args.target_pkg}", check=False)
                            time.sleep(1.0)
                            adb.shell(f"am start -n {args.target_pkg}/.MainActivity", check=True)
                    else:
                        rfb_seen_since = None
                time.sleep(0.5)
            if not connected:
                print(f"[app] warn: timed out after {args.connect_timeout}s waiting for live H.264 frame; proceeding anyway", file=sys.stderr)
            else:
                # Let initial lan->p2p handoff & keyframe refresh settle before Stage 1
                time.sleep(2.5)

        if args.wait_ready_sec > 0:
            print(f"[wait] waiting {args.wait_ready_sec:.1f}s before starting scenario...")
            time.sleep(args.wait_ready_sec)

        # Re-sync host-device clock right before stages in case emulator NTP stepped after boot
        clock_sync = adb.sync_clock(samples=5)
        print(f"[clock] stage-aligned offset={clock_sync['offsetMs']}ms (±{clock_sync['uncertaintyMs']}ms)")

        # 4. Run scenario stages
        stage_records = []
        with TouchInjector(
            adb=adb,
            touch_info=dev_info.touch,
            log_path=run_dir / "device-touches.jsonl",
            clock_offset_ms=clock_sync["offsetMs"],
        ) as injector:
            for stage in scenario["stages"]:
                sname = stage["name"]
                prof_name = stage.get("profile", "lan-clean")
                arena_mode = stage.get("arenaMode", "cursor-grid")
                print(f"[stage] {sname} (profile={prof_name}, arenaMode={arena_mode})")

                # Switch arena mode & clear previous trail/selection
                http_json(f"{arena_url}/api/mode", {"mode": arena_mode})
                http_json(f"{arena_url}/api/reset", {})

                # Apply network profile
                prof = resolve_profile(prof_name)
                if shaper_ctrl_url and args.net_mode in ("shaper", "both"):
                    http_json(f"{shaper_ctrl_url}/profile", {"name": prof_name})
                if emu_net and args.net_mode in ("emulator-tc", "both"):
                    if prof_name == "lan-clean":
                        emu_net.reset()
                    else:
                        emu_net.apply(prof)

                adb.reset_gfxinfo(args.target_pkg)
                settle_ms = stage.get("settleMs", 1000)
                if settle_ms > 0:
                    time.sleep(settle_ms / 1000.0)

                # Start screenrecord if enabled for this stage
                rec_proc = None
                remote_mp4 = f"/data/local/tmp/e2e_{sname}.mp4"
                local_mp4 = run_dir / f"video-{sname}.mp4"
                want_video = (not args.no_video) and bool(stage.get("recordVideo", True))
                if want_video:
                    rec_proc = adb.start_screenrecord(remote_path=remote_mp4)
                    time.sleep(0.35)

                start_ms = time.time() * 1000.0
                for act in stage.get("actions", []):
                    execute_action(act, injector, shaper_ctrl_url, emu_net, args.net_mode)
                end_ms = time.time() * 1000.0

                if rec_proc is not None:
                    try:
                        adb.stop_and_pull_screenrecord(rec_proc, remote_mp4, local_mp4)
                    except Exception as exc:
                        print(f"[stage] warn: screenrecord pull failed for {sname}: {exc}", file=sys.stderr)
                if want_video:
                    for snap_idx in (1, 2):
                        snap_file = run_dir / f"snap-{sname}-{snap_idx}.png"
                        try:
                            adb.screencap(snap_file)
                            probe = decode_video_file(snap_file)
                            if int(probe.get("decodedFrames", 0)) > 0:
                                break
                        except Exception as exc:
                            print(f"[stage] warn: fallback screencap {snap_idx} failed for {sname}: {exc}", file=sys.stderr)
                        time.sleep(0.6)

                gfx = adb.collect_gfxinfo(args.target_pkg)
                (run_dir / f"gfxinfo-{sname}.json").write_text(json.dumps(gfx, indent=2), encoding="utf-8")

                stage_records.append(
                    {
                        "name": sname,
                        "profile": prof_name,
                        "arenaMode": arena_mode,
                        "startMs": round(start_ms, 2),
                        "endMs": round(end_ms, 2),
                        "expectNoClick": stage.get("expectNoClick", False),
                        "expectSelection": stage.get("expectSelection", False),
                        "expectWheel": stage.get("expectWheel", False),
                        "expectPointerMoves": stage.get("expectPointerMoves", False),
                        "minPointerMoves": stage.get("minPointerMoves", 5),
                        "expectBarcode": stage.get("expectBarcode", False),
                    }
                )

        # Wait briefly for final arena event batch flush
        time.sleep(0.4)

        manifest = {
            "runId": run_id,
            "targetPackage": args.target_pkg,
            "scenario": scenario["name"],
            "device": dev_info.to_dict(),
            "clockSync": clock_sync,
            "stages": stage_records,
        }
        (run_dir / "manifest.json").write_text(json.dumps(manifest, indent=2, ensure_ascii=False), encoding="utf-8")

        # 5. Analyze all stages + decode recorded videos
        touches = read_jsonl(run_dir / "device-touches.jsonl")
        host_events = read_jsonl(run_dir / "host-events.jsonl")
        shaper_rows = read_jsonl(run_dir / "net-shaper.jsonl")
        logcat_info = parse_logcat_telemetry(run_dir / "logcat.txt", args.target_pkg)

        analyzed_stages = []
        for st in stage_records:
            vid_mp4 = run_dir / f"video-{st['name']}.mp4"
            vid_metrics = None
            if vid_mp4.exists() and vid_mp4.stat().st_size > 1024:
                print(f"[decode] decoding {vid_mp4.name} ...")
                vid_metrics = decode_video_file(vid_mp4)
            if not vid_metrics or int(vid_metrics.get("decodedFrames", 0)) == 0:
                for snap_idx in (1, 2):
                    snap_png = run_dir / f"snap-{st['name']}-{snap_idx}.png"
                    if not snap_png.exists():
                        continue
                    print(f"[decode] mp4 decoded 0 frames, falling back to {snap_png.name} ...")
                    snap_metrics = decode_video_file(snap_png)
                    if vid_metrics:
                        snap_metrics["mp4TotalVideoFrames"] = vid_metrics.get("totalVideoFrames", 0)
                        snap_metrics["mp4DurationMs"] = vid_metrics.get("durationMs", 0)
                    snap_metrics["fallbackSnap"] = True
                    vid_metrics = snap_metrics
                    if int(snap_metrics.get("decodedFrames", 0)) > 0:
                        break
            if vid_metrics is not None:
                (run_dir / f"video-{st['name']}.json").write_text(json.dumps(vid_metrics, indent=2), encoding="utf-8")
            gfx = json.loads((run_dir / f"gfxinfo-{st['name']}.json").read_text(encoding="utf-8"))
            analyzed_stages.append(
                analyze_stage(
                    st,
                    touches,
                    host_events,
                    shaper_rows,
                    vid_metrics,
                    gfx,
                    logcat_info.get("telem"),
                    clock_sync["offsetMs"],
                )
            )

        all_passed = all(s["passed"] for s in analyzed_stages) and len(logcat_info["crashes"]) == 0
        summary = {
            "runId": run_id,
            "targetPackage": args.target_pkg,
            "scenario": scenario["name"],
            "device": dev_info.to_dict(),
            "clockSync": clock_sync,
            "allPassed": all_passed,
            "stages": analyzed_stages,
            "logcat": {
                "telemCount": logcat_info["telemCount"],
                "crashes": logcat_info["crashes"],
            },
        }
        baseline = json.loads(Path(args.compare).read_text(encoding="utf-8")) if args.compare else None
        (run_dir / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False), encoding="utf-8")
        (run_dir / "report.html").write_text(render_html_report(summary, baseline), encoding="utf-8")

        print(f"[done] allPassed={all_passed}")
        print(f"[done] summary: {run_dir / 'summary.json'}")
        print(f"[done] report:  {run_dir / 'report.html'}")
        sys.exit(0 if all_passed else 1)
    finally:
        cleanup()


if __name__ == "__main__":
    main()
