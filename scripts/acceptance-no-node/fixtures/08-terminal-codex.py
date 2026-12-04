"""Synthetic interactive Codex process for the native terminal turn hooks."""

import json
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory


root = Path(sys.argv[1])
gateway = sys.argv[2]
if sys.argv[3:4] == ["app-server"]:
    tag = os.environ.get("MULTICC_08_CODEX_TAG", "A")
    codex_home = os.environ.get("CODEX_HOME", "")
    with (root / "rpc-starts").open("a", encoding="utf-8") as marker:
        marker.write(f"app-server\t{tag}\t{codex_home}\n")
    hook_cmd_file = root / "hook-cmd"
    hook_cmd = hook_cmd_file.read_text(encoding="utf-8").strip() if hook_cmd_file.is_file() else ""
    state_file = Path(codex_home) / "trust-state.json" if codex_home else None
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        msg = json.loads(line)
        req_id = msg.get("id")
        method = msg.get("method")
        params = msg.get("params") or {}
        if method == "initialize":
            print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"userAgent": "codex/0.164.0"}}), flush=True)
        elif method == "hooks/list":
            cwds = params.get("cwds") or [""]
            trusted = bool(state_file and state_file.is_file())
            hook = {
                "key": "k-session-start",
                "eventName": "SessionStart",
                "source": "sessionFlags",
                "command": hook_cmd,
                "currentHash": "hash-08",
                "trustStatus": "trusted" if trusted else "untrusted",
            }
            print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {"data": [{"cwd": cwds[0], "hooks": [hook]}]}}), flush=True)
        elif method == "config/batchWrite":
            if state_file:
                state_file.write_text(json.dumps(params), encoding="utf-8")
            print(json.dumps({"jsonrpc": "2.0", "id": req_id, "result": {}}), flush=True)
    sys.exit(0)

session = os.environ.get("MULTICC_TURN_HOOK_SESSION")
epoch = os.environ.get("MULTICC_TURN_HOOK_EPOCH")
if not session or not epoch:
    print("08 terminal hook environment missing", flush=True)
    sys.exit(1)

markers = root / session
markers.mkdir(exist_ok=True)
(markers / f"ready-{epoch}").touch()


def emit(event, turn, env=os.environ, **extra):
    payload = {"hook_event_name": event, "turn_id": turn, **extra}
    subprocess.run([gateway, "turn-hook"], input=json.dumps(payload), text=True, env=env,
                   check=True, timeout=5)


for line in sys.stdin:
    command = line.strip()
    if command == "exit":
        break
    action, turn, *override = command.split(":")
    if override:
        stale_epoch, = override
        spool = Path(os.environ["MULTICC_TURN_HOOK_SPOOL"]) / session
        # Verify the worker wrote the stale hook before publishing it to the live spool.
        with TemporaryDirectory(dir=markers) as staging:
            env = dict(os.environ, MULTICC_TURN_HOOK_EPOCH=stale_epoch, MULTICC_TURN_HOOK_SPOOL=staging)
            emit("UserPromptSubmit", turn, env=env, prompt=turn)
            event, = (Path(staging) / session).glob("*.json")
            record = json.loads(event.read_text(encoding="utf-8"))
            if record["epoch"] != int(stale_epoch) or record["turnId"] != turn:
                raise AssertionError("the native hook worker did not produce the intended stale hook")
            event.replace(spool / event.name)
            (markers / f"hook-{turn}").write_text(event.name, encoding="utf-8")
        continue
    if action == "prompt":
        emit("UserPromptSubmit", turn, prompt=turn)
    elif action == "complete":
        home = Path(os.environ["CODEX_HOME"])
        sessions = home / "sessions"
        sessions.mkdir(parents=True, exist_ok=True)
        transcript = sessions / f"{turn}.jsonl"
        row = {"type": "event_msg", "payload": {"type": "task_complete", "turn_id": turn}}
        transcript.write_text(json.dumps(row) + "\n", encoding="utf-8")
        emit("Stop", turn, transcript_path=str(transcript))
    else:
        raise ValueError(f"unknown terminal fixture action {action!r}")
