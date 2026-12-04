#!/usr/bin/env python3
"""Execute product acceptance against a committed candidate (Python 3.9+).

An all-item run exits 0 only after 28 passes. Exit 1 records a failed
assertion, 2 records a blocked or invalid run, and 3 is a passing subset.
Each worker's real exit status is included separately in summary.json.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import signal
import socket
import stat
import subprocess
import sys
from datetime import datetime, timezone

sys.dont_write_bytecode = True

from audit_manifest import manifest
from harness import Context, atomic_json, sha256
from scope import ITEMS

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
DEFAULT_DEADLINE = 180
DESKTOP_DEADLINE = 600


def git(*args):
    command = ["git", "-C", str(REPO), *args]
    env = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    result = subprocess.run(command, env=env, capture_output=True, text=True, timeout=15)
    if result.returncode:
        raise ValueError(f"{command!r} exited {result.returncode}: {result.stderr}")
    return result.stdout.strip()


def arguments():
    parser = argparse.ArgumentParser(description=__doc__)
    inventory = parser.add_mutually_exclusive_group()
    inventory.add_argument("--list", action="store_true")
    inventory.add_argument("--describe", action="store_true", help="print the 28-item contract as JSON without running")
    parser.add_argument("--gateway", type=Path, help="candidate multicc-gateway executable")
    parser.add_argument("--candidate", help="full candidate Git commit at clean HEAD")
    parser.add_argument("--output", type=Path, help="new evidence directory outside the repository")
    parser.add_argument("--item", choices=tuple(ITEMS), action="append")
    parser.add_argument("--runtime", type=Path, help="staged Rust service tree with public/ assets")
    parser.add_argument("--package", type=Path, help="extracted standalone release directory")
    parser.add_argument("--archive", type=Path, help="source ZIP or tar.gz for the extracted release")
    parser.add_argument("--desktop", type=Path, help="packaged Electron executable for a GUI worker")
    parser.add_argument("--deadline", type=int,
                        help="override the per-item limit in seconds (180, or 600 for desktop)")
    return parser


def now():
    return datetime.now(timezone.utc).isoformat()


def source_electron():
    configured = os.environ.get("MULTICC_ACCEPTANCE_ELECTRON")
    if configured:
        return Path(configured).expanduser().resolve()
    dist = REPO / "desktop" / "node_modules" / "electron" / "dist"
    executable = "Electron.app/Contents/MacOS/Electron" if sys.platform == "darwin" else "electron"
    return (dist / executable).resolve()


def linux_desktop_mounts(config):
    desktop = config.get("desktop") or config.get("sourceElectron")
    if config["item"] != "26" or not desktop or not Path(desktop).is_file():
        return [], {}
    package = Path(desktop).parent
    if config.get("desktop") and not (package / "resources").is_dir():
        # Let the case describe the malformed package.
        return [], {}
    display = os.environ.get("DISPLAY", "")
    local = re.fullmatch(r"(?:unix/?)?:(\d+)(?:\.\d+)?", display)
    if local is None:
        raise ValueError("Linux 桌面项需要本地 X11 DISPLAY，支持在 xvfb-run 中执行")
    display_socket = Path("/tmp/.X11-unix") / f"X{local[1]}"
    try:
        if not stat.S_ISSOCK(display_socket.stat().st_mode):
            raise ValueError(f"Linux 桌面项的 X11 路径不是 socket: {display_socket}")
    except FileNotFoundError as error:
        raise ValueError(f"Linux 桌面项缺少本地 X11 socket: {display_socket}") from error
    mounts = {package: package, display_socket: display_socket}
    environment = {}
    authority = os.environ.get("XAUTHORITY") or str(Path.home() / ".Xauthority")
    authority = Path(authority).expanduser().absolute()
    if authority.is_file():
        mounts[authority] = authority.resolve()
        environment["XAUTHORITY"] = str(authority)
    return [(source, destination) for destination, source in mounts.items()], environment


def vehicle(itemdir, config):
    command = [sys.executable, str(HERE / "run.py"), "--worker", str(itemdir)]
    if sys.platform == "darwin" and Path("/usr/bin/sandbox-exec").is_file():
        return command, "macOS sandbox-exec / restricted product subprocesses"
    if sys.platform == "linux" and shutil.which("bwrap"):
        # Linux workers and all descendents share the isolated loopback. Only
        # the item's own evidence / state directory is writable.
        hidden = [Path("/home"), Path("/root"), Path("/tmp"), Path("/run")]
        home = Path.home().resolve()
        if home != Path("/") and not any(home.is_relative_to(path) for path in hidden):
            hidden.append(home)
        mounts = []
        for path in hidden:
            if path.is_dir():
                mounts += ["--tmpfs", str(path)]
        sources = {HERE, Path(sys.executable).resolve()}
        sources.update(Path(config[key]) for key in ("gateway", "runtime", "package", "archive", "desktop")
                       if key in config and Path(config[key]).exists())
        if config["item"] == "26" and not config.get("desktop"):
            sources.update(REPO / name for name in ("public", "plugins", "skills", "package.json"))
            sources.update(REPO / "desktop" / name
                           for name in ("main.js", "preload.js", "package.json", "assets", "lib"))
        desktop_mounts, desktop_env = linux_desktop_mounts(config)
        for path in sorted(sources):
            if (any(path.is_relative_to(parent) for parent in hidden)
                    and not any(path.is_relative_to(destination) for _, destination in desktop_mounts)):
                mounts += ["--ro-bind", str(path), str(path)]
        for source, destination in desktop_mounts:
            if any(destination.is_relative_to(parent) for parent in hidden):
                mounts += ["--ro-bind", str(source), str(destination)]
        for key, value in desktop_env.items():
            mounts += ["--setenv", key, value]
        return [
            shutil.which("bwrap"), "--unshare-net", "--unshare-pid", "--unshare-ipc",
            "--die-with-parent", "--ro-bind", "/", "/", "--proc", "/proc",
            "--dev", "/dev", *mounts, "--bind", str(itemdir), str(itemdir), "--", *command,
        ], "Linux bubblewrap / isolated loopback"
    raise ValueError("需要 macOS sandbox-exec 或支持网络命名空间的 Linux bubblewrap")


def worker(itemdir):
    if sys.platform == "linux" and {"lo"} != {name for _, name in socket.if_nameindex()}:
        raise RuntimeError("isolated network must have only the loopback interface")
    print("worker started in the selected isolation boundary", flush=True)
    config = json.loads((itemdir / "input.json").read_text(encoding="utf-8"))
    return Context(itemdir, config, HERE).run()


def finish_timed_out_worker(child):
    try:
        child.terminate()
        child.wait(timeout=10)
    except subprocess.TimeoutExpired:
        pass
    except ProcessLookupError:
        pass
    # Descendants inherit the worker process group. Clean up any survivors
    # even if the worker exited while recording its interrupted result.
    try:
        os.killpg(child.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    child.wait()


def case_counts(trace):
    started, observed, passed = set(), set(), set()
    if trace.is_file():
        with trace.open(encoding="utf-8", errors="replace") as stream:
            for line in stream:
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    # A timed-out worker can be interrupted during the last write.
                    continue
                name = event.get("case") if isinstance(event, dict) else None
                if not isinstance(name, str):
                    continue
                kind = event.get("event")
                if kind == "case-start":
                    started.add(name)
                if event.get("observation") is True:
                    observed.add(name)
                if kind == "case-end" and event.get("status") == "passed":
                    passed.add(name)
    executed = started & observed
    return {
        "startedCases": len(started),
        "executedCases": len(executed),
        "passedCases": len(executed & passed),
    }


def run_item(itemdir, config, deadline):
    itemdir.mkdir()
    atomic_json(itemdir / "input.json", config)
    entry = {
        "item": config["item"], "scope": ITEMS[config["item"]][0], "started": now(),
        "cwd": str(itemdir), "exitCode": None, "phase": "isolation", "status": "blocked",
        "deadlineSeconds": deadline, "workerLog": str(itemdir / "worker.log"),
    }
    with (itemdir / "worker.log").open("w", encoding="utf-8") as log:
        try:
            command, isolation = vehicle(itemdir, config)
            entry.update(command=command, isolation=isolation)
            print(f"cwd={itemdir}\ncommand={command!r}\nisolation={isolation}", file=log, flush=True)
            child = subprocess.Popen(command, cwd=itemdir, stdout=log, stderr=subprocess.STDOUT,
                                     start_new_session=True)
            try:
                entry["exitCode"] = child.wait(timeout=deadline)
            except subprocess.TimeoutExpired:
                finish_timed_out_worker(child)
                entry.update(status="failed", exitCode=child.returncode, phase="timeout",
                             reason=f"worker exceeded {deadline}s")
        except OSError as error:
            entry["reason"] = str(error)
        except ValueError as error:
            entry["reason"] = str(error)
        result = itemdir / "result.json"
        if result.is_file():
            entry.update(report=str(result))
            if entry["phase"] != "timeout":
                try:
                    report = json.loads(result.read_text(encoding="utf-8"))
                    entry.update(status=report["status"], phase=report["phase"], cases=report["cases"],
                                 missing=report["missing"], reason=report["reason"], events=report["log"],
                                 cleanupErrors=report["cleanupErrors"])
                    if entry["exitCode"] != {"passed": 0, "failed": 1, "blocked": 2}[entry["status"]]:
                        entry.update(status="failed", phase="worker-exit", reason="report and exit disagree")
                except (ValueError, KeyError, OSError, TypeError) as error:
                    entry.update(status="failed", phase="worker-report", reason=str(error))
        elif "reason" not in entry:
            emitted = (itemdir / "worker.log").read_text(encoding="utf-8", errors="replace")
            if "Traceback (most recent call last)" in emitted or "worker started" in emitted:
                entry.update(status="failed", phase="worker-exit")
            entry["reason"] = "worker produced no result; see worker.log"
        trace = itemdir / "events.jsonl"
        if trace.is_file():
            entry["events"] = str(trace)
        entry.update(case_counts(trace))
        if entry["status"] == "passed" and (not entry["executedCases"]
                                             or entry["passedCases"] != len(entry.get("cases", []))):
            entry.update(status="failed", phase="worker-evidence",
                         reason="passing report lacks matching runtime case evidence")
        print(json.dumps(entry, ensure_ascii=False), file=log, flush=True)
    return entry


def main():
    parser = arguments()
    args = parser.parse_args()
    if args.deadline is not None and args.deadline <= 0:
        parser.error("--deadline must be positive")
    requested = list(dict.fromkeys(args.item or ITEMS))
    deadlines = {item: args.deadline or (DESKTOP_DEADLINE if item == "26" else DEFAULT_DEADLINE)
                 for item in ITEMS}
    if args.list:
        for item, (name, cases) in ITEMS.items():
            print(f"{item} {name} {' '.join(cases)}")
        return 0
    plan = manifest(REPO, [sys.executable, str(HERE / "run.py")], deadlines, requested)
    if args.describe:
        print(json.dumps(plan, ensure_ascii=False, indent=2))
        return 0
    if not (args.gateway and args.candidate and args.output):
        parser.error("--gateway, --candidate and --output are required")
    paths = {}
    for key in ("gateway", "runtime", "package", "archive", "desktop"):
        value = getattr(args, key)
        if value is not None:
            paths[key] = str(value.resolve())
    if "26" in requested and "desktop" not in paths:
        paths["sourceElectron"] = str(source_electron())
    output = args.output.resolve()
    try:
        if output.is_relative_to(REPO) or REPO.is_relative_to(output):
            raise ValueError("evidence must be stored outside the candidate checkout")
        if not re.fullmatch(r"(?:[a-f0-9]{40}|[a-f0-9]{64})", args.candidate):
            raise ValueError("candidate must be a full Git commit ID")
        if git("rev-parse", "HEAD") != args.candidate or git("status", "--porcelain",
                                                             "--untracked-files=all"):
            raise ValueError("candidate must match a clean checkout HEAD")
        binary = Path(paths["gateway"])
        if not binary.is_file() or not os.access(binary, os.X_OK):
            raise ValueError(f"candidate gateway is not executable: {binary}")
        output.mkdir(mode=0o700)
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        parser.error(str(error))

    plan.update(candidate=args.candidate, inputs=paths, output=str(output))
    plan_file = output / "acceptance-plan.json"
    atomic_json(plan_file, plan)
    summary = {
        "candidate": args.candidate, "checkout": str(REPO), "cwd": os.getcwd(),
        "argv": [sys.executable, *sys.argv], "started": now(), "inputs": paths,
        "inputHashes": {key: sha256(Path(paths[key])) for key in ("gateway", "desktop", "sourceElectron", "archive")
                        if key in paths and Path(paths[key]).is_file()},
        "requested": requested, "items": [], "plan": str(plan_file),
        "executedItems": 0, "executedCases": 0, "passedCases": 0, "passed": 0,
    }
    atomic_json(output / "summary.json", summary)
    for item in requested:
        entry = run_item(output / item, {**paths, "item": item, "candidate": args.candidate,
                                        "gatewayHash": summary["inputHashes"]["gateway"]}, deadlines[item])
        summary["items"].append(entry)
        summary["executedItems"] += int(entry["executedCases"] > 0)
        summary["executedCases"] += entry["executedCases"]
        summary["passedCases"] += entry["passedCases"]
        summary["passed"] += int(entry["status"] == "passed")
        atomic_json(output / "summary.json", summary)
        print(f"{item} {entry['status']} {entry['phase']} {entry['workerLog']}", flush=True)

    passed = summary["passed"]
    summary["finished"] = now()
    summary["fullAcceptance"] = passed == summary["executedItems"] == len(ITEMS)
    if git("rev-parse", "HEAD") != args.candidate or git("status", "--porcelain",
                                                         "--untracked-files=all"):
        summary.update(fullAcceptance=False, exitCode=2, candidateChanged=True)
    else:
        summary["exitCode"] = (0 if summary["fullAcceptance"] else
                               3 if passed == len(requested) else
                               1 if any(entry["status"] == "failed" for entry in summary["items"]) else 2)
    atomic_json(output / "summary.json", summary)
    print(f"{passed}/{len(requested)} items passed  {summary['executedCases']} cases executed  "
          f"fullAcceptance={summary['fullAcceptance']}  {output}")
    return summary["exitCode"]


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--worker":
        sys.exit(worker(Path(sys.argv[2]).resolve()))
    sys.exit(main())
