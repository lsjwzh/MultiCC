#!/usr/bin/env python3
"""Metrics analyzer & self-contained HTML report generator for Mobile E2E runs.

Ingests:
  - device-touches.jsonl (injected MT events with host/device timestamps)
  - host-events.jsonl    (Mac arena pointer, wheel, selection, heartbeat events)
  - net-shaper.jsonl     (optional bidirectional proxy throughput/profile trace)
  - logcat.txt           (optional RS_TELEM structured app telemetry + crash scan)
  - video-*.json         (optional AVFoundation 24-bit barcode video decode results)
  - gfxinfo-*.json       (optional Android dumpsys gfxinfo metrics)

Produces:
  - summary.json (machine-readable baseline for diffing across commits/targets)
  - report.html  (dark-theme interactive report with inline SVG time-series charts)
"""

from __future__ import annotations

import argparse
import html
import json
import math
import re
import subprocess
from pathlib import Path


DECODE_SWIFT_SRC = Path(__file__).with_name("decode_video.swift")
DECODE_BIN_CACHE = Path("/tmp/multicc-mobile-e2e/bin/decode_video")


def ensure_video_decoder() -> Path:
    """Compile decode_video.swift once into /tmp cache if missing or outdated."""
    DECODE_BIN_CACHE.parent.mkdir(parents=True, exist_ok=True)
    need_build = (
        not DECODE_BIN_CACHE.exists()
        or DECODE_BIN_CACHE.stat().st_mtime < DECODE_SWIFT_SRC.stat().st_mtime
    )
    if need_build:
        subprocess.run(
            ["swiftc", "-O", str(DECODE_SWIFT_SRC), "-o", str(DECODE_BIN_CACHE)],
            check=True,
            capture_output=True,
            text=True,
        )
    return DECODE_BIN_CACHE


def decode_video_file(mp4_path: Path, max_samples: int = 1200) -> dict:
    bin_path = ensure_video_decoder()
    res = subprocess.run(
        [str(bin_path), str(mp4_path), "--max-samples", str(max_samples)],
        capture_output=True,
        text=True,
        timeout=120,
    )
    if res.stdout.strip():
        return json.loads(res.stdout)
    return {"ok": False, "error": res.stderr.strip() or f"exit {res.returncode}"}


def read_jsonl(path: Path) -> list[dict]:
    if not path or not path.exists():
        return []
    rows = []
    with open(path, "r", encoding="utf-8", errors="replace") as fh:
        for line in fh:
            line = line.strip()
            if not line:
                continue
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError:
                continue
    return rows


def percentile(values: list[float], p: float) -> float:
    if not values:
        return 0.0
    s = sorted(values)
    idx = min(len(s) - 1, max(0, int(round((len(s) - 1) * p))))
    return round(s[idx], 2)


def analyze_stage(
    stage_meta: dict,
    touches: list[dict],
    host_events: list[dict],
    shaper_rows: list[dict],
    video_metrics: dict | None,
    gfxinfo: dict | None,
    telem_rows: list[dict] | None = None,
    clock_offset_ms: float = 0.0,
) -> dict:
    t0 = stage_meta["startMs"]
    t1 = stage_meta["endMs"]
    # Allow small post-stage window to capture trailing pointerup / stuck-button heartbeat
    stage_touches = [e for e in touches if t0 <= e.get("hostTsMs", 0) <= t1]
    stage_host = [e for e in host_events if t0 <= e.get("hostTsMs", 0) <= t1 + 800]
    stage_shaper = [e for e in shaper_rows if t0 <= e.get("hostTsMs", 0) <= t1]
    # Align device-clock RS_TELEM timestamps into host epoch milliseconds
    stage_telem = [
        e for e in (telem_rows or [])
        if t0 - 1000 <= (e.get("tsMs", 0) + clock_offset_ms) <= t1 + 1000
    ]

    pointer_moves = [e for e in stage_host if e.get("type") == "pointermove"]
    pointer_downs = [e for e in stage_host if e.get("type") == "pointerdown"]
    pointer_ups = [e for e in stage_host if e.get("type") == "pointerup"]
    wheel_events = [e for e in stage_host if e.get("type") == "wheel"]
    sel_events = [e for e in stage_host if e.get("type") == "selectionchange"]

    # 1. Pointer cadence & smoothness (inter-arrival gaps during active movement)
    move_gaps = []
    for a, b in zip(pointer_moves, pointer_moves[1:]):
        dt = b["hostTsMs"] - a["hostTsMs"]
        if 0 < dt < 500:
            move_gaps.append(dt)
    active_span_s = (
        max(0.001, (pointer_moves[-1]["hostTsMs"] - pointer_moves[0]["hostTsMs"]) / 1000.0)
        if len(pointer_moves) >= 2
        else 0.0
    )
    pointer_hz = round(len(pointer_moves) / active_span_s, 1) if active_span_s > 0.1 else 0.0

    # 2. Input onset latency: pair each gesture 'down' (or drag start) with first host pointer response
    onset_latencies = []
    down_touches = [e for e in stage_touches if e.get("phase") == "down"]
    host_interactive = [e for e in stage_host if e.get("type") in ("pointermove", "pointerdown", "wheel")]
    for dt_ev in down_touches:
        ts = dt_ev["hostTsMs"]
        for he in host_interactive:
            delta = he["hostTsMs"] - ts
            if 0 <= delta <= 1500:
                onset_latencies.append(delta)
                break

    # 3. Stuck-button check: after final touch 'up' + 400ms settle, host buttons must be 0
    up_touches = [e for e in stage_touches if e.get("phase") == "up"]
    stuck_button = False
    final_buttons = 0
    if up_touches:
        last_up_ms = up_touches[-1]["hostTsMs"]
        after_up = [e for e in stage_host if e.get("hostTsMs", 0) >= last_up_ms + 350 and "buttons" in e]
        if after_up:
            final_buttons = int(after_up[-1].get("buttons", 0))
            stuck_button = final_buttons != 0
        elif pointer_downs and len(pointer_downs) > len(pointer_ups):
            stuck_button = True
            final_buttons = 1

    # 4. Unexpected clicks in pan-only / view-only stages
    expect_no_click = bool(stage_meta.get("expectNoClick", False))
    unexpected_clicks = len(pointer_downs) if expect_no_click else 0

    # 5. Shaper throughput averages
    down_kbps_avg = (
        round(sum(r.get("downKbpsActual", 0.0) for r in stage_shaper) / len(stage_shaper), 1)
        if stage_shaper
        else None
    )
    up_kbps_avg = (
        round(sum(r.get("upKbpsActual", 0.0) for r in stage_shaper) / len(stage_shaper), 1)
        if stage_shaper
        else None
    )

    max_sel_len = max((int(e.get("length", 0)) for e in sel_events), default=0)
    wheel_total_dy = round(sum(float(e.get("dy", 0.0)) for e in wheel_events), 1)

    # Gate checks
    checks = []
    checks.append({
        "name": "no_stuck_button",
        "pass": not stuck_button,
        "detail": f"finalButtons={final_buttons}",
    })
    if expect_no_click:
        checks.append({
            "name": "no_accidental_click",
            "pass": unexpected_clicks == 0,
            "detail": f"pointerdowns={unexpected_clicks}",
        })
    if stage_meta.get("expectSelection"):
        checks.append({
            "name": "selection_created",
            "pass": max_sel_len > 0,
            "detail": f"maxSelectedChars={max_sel_len}",
        })
    if stage_meta.get("expectWheel"):
        checks.append({
            "name": "wheel_received",
            "pass": len(wheel_events) > 0,
            "detail": f"wheelEvents={len(wheel_events)}, dy={wheel_total_dy}",
        })
    if stage_meta.get("expectPointerMoves"):
        min_moves = int(stage_meta.get("minPointerMoves", 5))
        checks.append({
            "name": "pointer_moves_received",
            "pass": len(pointer_moves) >= min_moves,
            "detail": f"pointerMoves={len(pointer_moves)} (min={min_moves})",
        })
    if stage_meta.get("expectBarcode"):
        decoded_n = int((video_metrics or {}).get("decodedFrames", 0))
        checks.append({
            "name": "barcode_video_decoded",
            "pass": decoded_n > 0,
            "detail": f"decodedFrames={decoded_n}, effFps={(video_metrics or {}).get('effectiveFps', 0)}",
        })

    def _avg(vals):
        clean = [float(v) for v in vals if v is not None]
        return round(sum(clean) / len(clean), 1) if clean else None

    telem_summary = {
        "samples": len(stage_telem),
        "avgAppFps": _avg([r.get("fps") for r in stage_telem]),
        "avgTargetKbps": _avg([r.get("targetKbps") for r in stage_telem]),
        "minTargetKbps": min((r["targetKbps"] for r in stage_telem if r.get("targetKbps") is not None), default=None),
        "avgRecvKbps": _avg([r.get("recvKbps") for r in stage_telem]),
        "avgAppliedKbps": _avg([r.get("appliedKbps") for r in stage_telem]),
        "avgRttMs": _avg([r.get("rttMs") for r in stage_telem]),
        "linkPaths": sorted({str(r.get("linkPath")) for r in stage_telem if r.get("linkPath")}),
        "h264Active": any(bool(r.get("h264Active")) for r in stage_telem),
    }

    return {
        "name": stage_meta["name"],
        "profile": stage_meta.get("profile", "lan-clean"),
        "arenaMode": stage_meta.get("arenaMode", "cursor-grid"),
        "durationMs": round(t1 - t0, 1),
        "touchFramesInjected": len(stage_touches),
        "hostEvents": {
            "pointerMoves": len(pointer_moves),
            "pointerDowns": len(pointer_downs),
            "pointerUps": len(pointer_ups),
            "wheelEvents": len(wheel_events),
            "wheelTotalDy": wheel_total_dy,
            "maxSelectedChars": max_sel_len,
            "pointerHz": pointer_hz,
            "moveGapP50Ms": percentile(move_gaps, 0.50),
            "moveGapP95Ms": percentile(move_gaps, 0.95),
            "moveGapMaxMs": round(max(move_gaps), 2) if move_gaps else 0.0,
            "onsetLatencyP50Ms": percentile(onset_latencies, 0.50),
            "onsetLatencyP95Ms": percentile(onset_latencies, 0.95),
            "stuckButton": stuck_button,
        },
        "network": {
            "downKbpsAvg": down_kbps_avg,
            "upKbpsAvg": up_kbps_avg,
            "samples": len(stage_shaper),
        },
        "telemetry": telem_summary,
        "video": video_metrics or {},
        "gfxinfo": gfxinfo or {},
        "checks": checks,
        "passed": all(c["pass"] for c in checks),
    }


def parse_logcat_telemetry(logcat_path: Path, target_pkg: str = "") -> dict:
    if not logcat_path or not logcat_path.exists():
        return {"telemCount": 0, "crashes": [], "otherCrashes": [], "telem": []}
    telem = []
    crashes = []
    other_crashes = []
    pat = re.compile(r"RS_TELEM\s+(\{.*\})")
    lines = logcat_path.read_text(encoding="utf-8", errors="replace").splitlines()
    for idx, line in enumerate(lines):
        m = pat.search(line)
        if m:
            try:
                telem.append(json.loads(m.group(1)))
            except json.JSONDecodeError:
                pass
        elif "FATAL EXCEPTION" in line or "ANR in " in line:
            context = "\n".join(lines[idx : idx + 4])
            if not target_pkg or target_pkg in context:
                crashes.append(line.strip()[:200])
            else:
                other_crashes.append(line.strip()[:200])
    return {
        "telemCount": len(telem),
        "crashes": crashes[:20],
        "otherCrashes": other_crashes[:20],
        "telem": telem[-500:],
    }


def build_svg_bar_chart(stages: list[dict], title: str, getter, unit: str, color: str) -> str:
    vals = [(s["name"], getter(s)) for s in stages]
    max_v = max((v for _, v in vals if v is not None and v > 0), default=1.0)
    w = 640
    h = 44 + len(vals) * 34
    bars = []
    for i, (label, val) in enumerate(vals):
        y = 34 + i * 34
        v = float(val or 0.0)
        bw = max(2.0, (v / max_v) * 360.0) if max_v > 0 else 2.0
        bars.append(
            f'<text x="8" y="{y + 16}" fill="#c9d1d9" font-size="12">{html.escape(label[:22])}</text>'
            f'<rect x="175" y="{y + 3}" width="{bw:.1f}" height="18" rx="4" fill="{color}" />'
            f'<text x="{182 + bw:.1f}" y="{y + 16}" fill="#e6edf3" font-size="12">{v:.1f} {html.escape(unit)}</text>'
        )
    return (
        f'<svg viewBox="0 0 {w} {h}" width="100%" style="max-width:{w}px;background:#161b22;border:1px solid #30363d;border-radius:8px;">'
        f'<text x="12" y="20" fill="#58a6ff" font-size="13" font-weight="bold">{html.escape(title)}</text>'
        + "".join(bars)
        + "</svg>"
    )


def render_html_report(summary: dict, baseline: dict | None = None) -> str:
    stages = summary.get("stages", [])
    base_by_name = {s["name"]: s for s in (baseline or {}).get("stages", [])}

    def fmt_delta(curr, prev, lower_is_better=True):
        if curr is None or prev is None:
            return ""
        d = curr - prev
        if abs(d) < 0.05:
            return ' <span class="muted">(=)</span>'
        good = (d < 0) if lower_is_better else (d > 0)
        cls = "ok" if good else "bad"
        sign = "+" if d > 0 else ""
        return f' <span class="{cls}">({sign}{d:.1f})</span>'

    rows_html = []
    for s in stages:
        he = s["hostEvents"]
        vid = s.get("video") or {}
        gfx = s.get("gfxinfo") or {}
        net = s.get("network") or {}
        b = base_by_name.get(s["name"])
        b_he = (b or {}).get("hostEvents", {})
        b_vid = (b or {}).get("video", {})

        eff_fps = vid.get("effectiveFps")
        max_freeze = vid.get("maxFreezeMs")
        p50_lat = he.get("onsetLatencyP50Ms")
        gap_p95 = he.get("moveGapP95Ms")
        telem = s.get("telemetry") or {}
        app_telem_str = (
            f"fps={telem.get('avgAppFps', '-')}<br>"
            f"<span class='muted'>tgt={telem.get('avgTargetKbps', '-')}k rtt={telem.get('avgRttMs', '-')}ms</span>"
            if telem.get("samples", 0) > 0
            else "-"
        )

        status_badge = '<span class="badge pass">PASS</span>' if s["passed"] else '<span class="badge fail">FAIL</span>'
        rows_html.append(
            "<tr>"
            f"<td><strong>{html.escape(s['name'])}</strong><br><span class='muted'>{html.escape(s['profile'])} / {html.escape(s['arenaMode'])}</span></td>"
            f"<td>{status_badge}</td>"
            f"<td>{he['pointerHz']} Hz<br><span class='muted'>{he['pointerMoves']} pts</span></td>"
            f"<td>{p50_lat} ms{fmt_delta(p50_lat, b_he.get('onsetLatencyP50Ms'), True)}</td>"
            f"<td>{gap_p95} ms{fmt_delta(gap_p95, b_he.get('moveGapP95Ms'), True)}</td>"
            f"<td>{eff_fps if eff_fps is not None else '-'} fps{fmt_delta(eff_fps, b_vid.get('effectiveFps'), False)}</td>"
            f"<td>{max_freeze if max_freeze is not None else '-'} ms<br><span class='muted'>&gt;250ms: {vid.get('freezeCountOver250ms', '-')}</span></td>"
            f"<td>{app_telem_str}</td>"
            f"<td>{gfx.get('jankyPct', '-')}%</td>"
            f"<td>{net.get('downKbpsAvg', '-')} / {net.get('upKbpsAvg', '-')}</td>"
            f"<td>{'STUCK!' if he['stuckButton'] else 'OK'}</td>"
            "</tr>"
        )

    fps_chart = build_svg_bar_chart(stages, "Effective Video FPS (Barcode Verified)", lambda s: (s.get("video") or {}).get("effectiveFps", 0), "fps", "#3fb950")
    gap_chart = build_svg_bar_chart(stages, "Pointer Move Gap P95 (Lower = Smoother)", lambda s: s["hostEvents"].get("moveGapP95Ms", 0), "ms", "#58a6ff")
    lat_chart = build_svg_bar_chart(stages, "Input Onset Latency P50 (Lower = Snappier)", lambda s: s["hostEvents"].get("onsetLatencyP50Ms", 0), "ms", "#d29922")

    dev = summary.get("device", {})
    clk = summary.get("clockSync", {})
    overall = "PASS" if summary.get("allPassed") else "FAIL"
    overall_cls = "pass" if summary.get("allPassed") else "fail"

    return f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>Mobile E2E Benchmark Report — {html.escape(summary.get('runId', ''))}</title>
<style>
  body {{ margin:0; padding:24px; background:#0d1117; color:#e6edf3; font-family:-apple-system,BlinkMacSystemFont,ui-sans-serif,sans-serif; }}
  h1, h2 {{ margin:0 0 12px 0; }}
  .meta {{ display:flex; flex-wrap:wrap; gap:12px; margin-bottom:20px; }}
  .chip {{ background:#161b22; border:1px solid #30363d; border-radius:8px; padding:8px 12px; font-size:13px; }}
  .badge {{ display:inline-block; padding:2px 8px; border-radius:999px; font-size:12px; font-weight:700; }}
  .badge.pass {{ background:#193b25; color:#3fb950; border:1px solid #2ea043; }}
  .badge.fail {{ background:#3b1216; color:#f85149; border:1px solid #f85149; }}
  table {{ width:100%; border-collapse:collapse; background:#161b22; border:1px solid #30363d; border-radius:8px; overflow:hidden; margin-bottom:24px; font-size:13px; }}
  th, td {{ padding:10px 12px; border-bottom:1px solid #21262d; text-align:left; vertical-align:top; }}
  th {{ background:#1c2128; color:#8b949e; font-weight:600; }}
  .muted {{ color:#8b949e; font-size:12px; }}
  .ok {{ color:#3fb950; }}
  .bad {{ color:#f85149; }}
  .charts {{ display:grid; grid-template-columns:repeat(auto-fit, minmax(360px, 1fr)); gap:16px; }}
</style>
</head>
<body>
  <h1>Mobile E2E Performance &amp; Gesture Report <span class="badge {overall_cls}">{overall}</span></h1>
  <div class="meta">
    <div class="chip">Run ID: <strong>{html.escape(summary.get('runId', '-'))}</strong></div>
    <div class="chip">Target Package: <strong>{html.escape(summary.get('targetPackage', '-'))}</strong></div>
    <div class="chip">Scenario: <strong>{html.escape(summary.get('scenario', '-'))}</strong></div>
    <div class="chip">Device: <strong>{html.escape(str(dev.get('serial', '-')))} ({dev.get('arch', '-')}, {dev.get('screen_width', '-')}x{dev.get('screen_height', '-')})</strong></div>
    <div class="chip">Clock Sync: <strong>offset {clk.get('offsetMs', '-')} ms (±{clk.get('uncertaintyMs', '-')} ms)</strong></div>
    <div class="chip">Crashes/ANR: <strong>{len((summary.get('logcat') or {}).get('crashes', []))}</strong></div>
  </div>

  <table>
    <thead>
      <tr>
        <th>Stage / Profile</th>
        <th>Gate</th>
        <th>Pointer Rate</th>
        <th>Input Latency P50</th>
        <th>Move Gap P95</th>
        <th>Effective FPS</th>
        <th>Max Freeze</th>
        <th>App Telemetry</th>
        <th>Janky</th>
        <th>Net Down/Up (kbps)</th>
        <th>Stuck Btn</th>
      </tr>
    </thead>
    <tbody>
      {''.join(rows_html)}
    </tbody>
  </table>

  <h2>Visual Summary</h2>
  <div class="charts">
    {fps_chart}
    {gap_chart}
    {lat_chart}
  </div>
</body>
</html>
"""


def main():
    parser = argparse.ArgumentParser(description="Analyze Mobile E2E artifacts or decode a single MP4")
    sub = parser.add_subparsers(dest="cmd", required=True)

    p_vid = sub.add_parser("decode-video")
    p_vid.add_argument("mp4")

    p_run = sub.add_parser("summarize")
    p_run.add_argument("--run-dir", required=True)
    p_run.add_argument("--compare", default="")

    args = parser.parse_args()
    if args.cmd == "decode-video":
        print(json.dumps(decode_video_file(Path(args.mp4)), indent=2))
        return

    run_dir = Path(args.run_dir)
    manifest = json.loads((run_dir / "manifest.json").read_text(encoding="utf-8"))
    touches = read_jsonl(run_dir / "device-touches.jsonl")
    host_events = read_jsonl(run_dir / "host-events.jsonl")
    shaper_rows = read_jsonl(run_dir / "net-shaper.jsonl")
    logcat_info = parse_logcat_telemetry(run_dir / "logcat.txt", manifest.get("targetPackage", ""))

    stages_out = []
    for st in manifest.get("stages", []):
        vid_json_path = run_dir / f"video-{st['name']}.json"
        vid_mp4_path = run_dir / f"video-{st['name']}.mp4"
        vid_metrics = None
        if vid_json_path.exists():
            vid_metrics = json.loads(vid_json_path.read_text(encoding="utf-8"))
        elif vid_mp4_path.exists():
            vid_metrics = decode_video_file(vid_mp4_path)
            vid_json_path.write_text(json.dumps(vid_metrics, indent=2), encoding="utf-8")

        gfx_path = run_dir / f"gfxinfo-{st['name']}.json"
        gfx = json.loads(gfx_path.read_text(encoding="utf-8")) if gfx_path.exists() else None
        clk_off = float((manifest.get("clockSync") or {}).get("offsetMs", 0.0))
        stages_out.append(analyze_stage(st, touches, host_events, shaper_rows, vid_metrics, gfx, logcat_info.get("telem"), clk_off))

    all_passed = all(s["passed"] for s in stages_out) and len(logcat_info["crashes"]) == 0
    summary = {
        "runId": manifest.get("runId"),
        "targetPackage": manifest.get("targetPackage"),
        "scenario": manifest.get("scenario"),
        "device": manifest.get("device"),
        "clockSync": manifest.get("clockSync"),
        "allPassed": all_passed,
        "stages": stages_out,
        "logcat": {
            "telemCount": logcat_info["telemCount"],
            "crashes": logcat_info["crashes"],
        },
    }
    baseline = json.loads(Path(args.compare).read_text(encoding="utf-8")) if args.compare else None
    (run_dir / "summary.json").write_text(json.dumps(summary, indent=2, ensure_ascii=False), encoding="utf-8")
    (run_dir / "report.html").write_text(render_html_report(summary, baseline), encoding="utf-8")
    print(json.dumps({"ok": True, "allPassed": all_passed, "summary": str(run_dir / "summary.json"), "report": str(run_dir / "report.html")}, indent=2))


if __name__ == "__main__":
    main()
