"""Invoke the production SQLite owner subprocess and capture its framed transport."""

import json
from pathlib import Path
import subprocess
import time

from harness import sha256


def exchange(ctx, name, requests):
    command = ctx.sandbox([ctx.config["gateway"], "orchestration-owner"])
    if sha256(Path(ctx.config["gateway"])) != ctx.config["gatewayHash"]:
        raise AssertionError("SQLite owner executable changed during the run")
    database = ctx.state / "isolated-owner.sqlite"
    messages = [{"version": 33, "file": str(database), "now": int(time.time() * 1000), "policy": {}},
                *requests]
    frames = bytearray()
    for message in messages:
        payload = json.dumps(message, separators=(",", ":")).encode()
        frames.extend(len(payload).to_bytes(8, "big"))
        frames.extend(payload)
    (ctx.root / f"{name}.request").write_bytes(frames)
    ctx.event("owner-request", command=command, cwd=str(ctx.work), request=messages,
              transport=f"{name}.request")
    with (ctx.root / f"{name}.log").open("wb") as stderr:
        result = subprocess.run(command, input=frames, stdout=subprocess.PIPE, stderr=stderr,
                                cwd=ctx.work, env=ctx.env, timeout=15)
    (ctx.root / f"{name}.response").write_bytes(result.stdout)
    ctx.event("owner-exit", exitCode=result.returncode, log=f"{name}.log",
              transport=f"{name}.response")
    ctx.require(result.returncode == 0, "the production SQLite owner exited successfully")
    replies = []
    offset = 0
    while offset + 8 <= len(result.stdout):
        size = int.from_bytes(result.stdout[offset:offset + 8], "big")
        offset += 8
        if not size or offset + size > len(result.stdout):
            raise AssertionError("owner response truncated")
        value = json.loads(result.stdout[offset:offset + size])
        offset += size
        replies.append(value)
        ctx.event("owner-response", evidence=True, command=name, body=value)
    ctx.require(offset == len(result.stdout) and len(replies) == len(messages)
                and replies[0].get("ok") is True, "owner replied once per framed request")
    return replies[1:]
