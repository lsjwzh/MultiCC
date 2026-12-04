"""Record the raw handoff prompt while running item 06's app-server peer."""

import json
import os
from pathlib import Path
import runpy
import sys


def observe(source, trace):
    for line in source:
        request = json.loads(line)
        if request.get("method") == "turn/start":
            parts = request["params"]["input"]
            prompts = [part["text"] for part in parts if part.get("type") == "text"]
            with trace.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps({"pid": os.getpid(), "cwd": os.getcwd(), "prompts": prompts}) + "\n")
        yield line


if __name__ == "__main__":
    root = Path(__file__).resolve().parent
    if sys.argv[1:2] == ["app-server"]:
        sys.stdin = observe(sys.stdin, root / "turn-prompts.jsonl")
    runpy.run_path(str(root / "codex"), run_name="__main__")
