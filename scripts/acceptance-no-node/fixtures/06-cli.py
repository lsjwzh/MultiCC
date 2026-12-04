"""Local CLI protocol peers for item 06. The gateway launches each as a child."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time


ROOT = Path(__file__).resolve().parent
ARGS = sys.argv[1:]
CLI = Path(__file__).name


def record(event, **fields):
    row = dict(event=event, cli=CLI, pid=os.getpid(), **fields)
    with (ROOT / "cli-events.jsonl").open("a", encoding="utf-8") as log:
        log.write(json.dumps(row) + "\n")


def emit(**frame):
    print(json.dumps(frame), flush=True)


def option(name):
    for i, arg in enumerate(ARGS):
        if arg == name and i + 1 < len(ARGS):
            return ARGS[i + 1]
        if arg.startswith(name + "="):
            return arg[len(name) + 1:]
    return None


def codex_exec():
    prompt = sys.stdin.read()
    if prompt not in ("exec-first", "exec-resumed", "exec-wrong-id"):
        raise ValueError("unexpected exec stdin")
    thread = "th_exec_06" if prompt != "exec-wrong-id" else "unexpected_06"
    record("exec", prompt=prompt, jsonFlag="--json" in ARGS,
           skipRepo="--skip-git-repo-check" in ARGS, stdinArg=ARGS[-1] == "-",
           resume=option("resume"), cwd=os.getcwd())
    emit(type="thread.started", thread_id=thread)
    emit(type="item.completed", item={"id": "exec-msg", "type": "agent_message", "text": prompt + " reply"})
    emit(type="turn.completed", usage={"input_tokens": 11, "cached_input_tokens": 3, "output_tokens": 4})


def relay_prompt(text):
    # Some relays wrap the user prompt with workspace instructions.
    for prompt in ("relay-06-hold", "relay-06-normal", "relay-06-router"):
        if prompt in text:
            return prompt
    raise ValueError("missing relay fixture prompt")


def app_server():
    if ARGS[:3] != ["app-server", "--listen", "stdio://"]:
        raise ValueError("unexpected Codex invocation")
    thread = "th_app_06"
    for line in sys.stdin:
        rpc = json.loads(line)
        method, params = rpc["method"], rpc.get("params", {})
        if method == "initialize":
            version = "0.153.9" if (ROOT / "old-version").exists() else "0.154.0"
            record("initialize", version=version)
            emit(id=rpc["id"], result={"userAgent": "codex/" + version})
        elif method in ("thread/start", "thread/resume"):
            thread = params.get("threadId", thread)
            record(method, cwd=os.getcwd(), requestedCwd=params.get("cwd"),
                   requestedThread=params.get("threadId"), excludeTurns=params.get("excludeTurns"),
                   sandbox=params.get("sandbox"), approval=params.get("approvalPolicy"))
            emit(id=rpc["id"], result={"thread": {"id": thread}})
        elif method == "turn/start":
            prompt = params["input"][0]["text"]
            if prompt not in ("app-first", "app-resumed", "app-hold", "app-after-cancel"):
                prompt = relay_prompt(prompt)
            record("turn/start", prompt=prompt, thread=params["threadId"])
            turn = "turn-" + prompt
            text = prompt + " reply"
            common = {"threadId": thread, "turnId": turn}
            emit(id=rpc["id"], result={"turn": {"id": turn, "status": "inProgress"}})
            emit(method="turn/started", params=dict(common, turn={"id": turn}))
            emit(method="item/agentMessage/delta", params=dict(common, itemId="msg", delta=text))
            if prompt.endswith("-hold"):
                continue
            item = {"id": "msg", "type": "agentMessage", "text": text}
            emit(method="item/completed", params=dict(common, item=item))
            usage = {"inputTokens": 11, "cachedInputTokens": 3, "outputTokens": 4}
            emit(method="thread/tokenUsage/updated", params=dict(common, tokenUsage={"last": usage}))
            emit(method="turn/completed", params=dict(common, turn={"id": turn, "status": "completed"}))


def router_inventory():
    # Use only the candidate's own stdio command and the live turn's environment.
    config = json.loads(option("--mcp-config") or "{}").get("mcpServers", {}).get("multicc_router")
    if not config:
        return "blocked: no turn router configuration"
    if config.get("args") != ["router-mcp"]:
        return "blocked: native router-mcp not configured"
    if Path(config["command"]).resolve() != Path((ROOT / "gateway-path").read_text()).resolve():
        return "unexpected router binary"
    if not os.environ.get("MULTICC_ROUTER_CAPABILITY"):
        return "blocked: no turn router capability"
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "06", "version": "1"}}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "list_machines", "arguments": {}}},
    ]
    child = subprocess.run([config["command"], "router-mcp"], text=True, capture_output=True,
                           input="".join(json.dumps(r) + "\n" for r in requests), timeout=9)
    if child.returncode:
        return "router command failed"
    responses = {r["id"]: r for r in map(json.loads, child.stdout.splitlines()) if "id" in r}
    if not responses.get(1, {}).get("result", {}).get("capabilities", {}).get("tools"):
        return "router initialization failed"
    result = responses.get(2, {}).get("result", {})
    data = result.get("structuredContent", {})
    if data.get("code") in ("rust_backend_unavailable", "node_runtime_absent", "router_owner_unavailable"):
        return "blocked: " + data["code"]
    if (result.get("isError") is False and data.get("machines") == []
            and data.get("self", {}).get("local") is True and data["self"].get("id")):
        return json.dumps(data)
    return "unexpected router tool result"


def claude_chat():
    resume = option("--resume")
    record("claude-chat", streamInput=option("--input-format") == "stream-json",
           thread=resume or option("--session-id"), resume=bool(resume))
    for line in sys.stdin:
        frame = json.loads(line)
        if frame["type"] == "control_request":
            record("control", subtype=frame["request"]["subtype"])
            emit(type="control_response", response={"subtype": "success", "request_id": frame["request_id"],
                                                    "response": {}})
        elif frame["type"] == "user":
            content = frame["message"]["content"]
            prompt = content if isinstance(content, str) else next(p["text"] for p in content if p["type"] == "text")
            if prompt == "hold":
                emit(type="stream_event", event={"type": "content_block_delta", "index": 0,
                                                 "delta": {"type": "text_delta", "text": "partial-held"}})
            elif prompt in ("first", "second", "router-client-06"):
                if prompt == "router-client-06":
                    emit(type="stream_event", event={"type": "content_block_delta", "index": 0,
                                                     "delta": {"type": "text_delta", "text": "router ready"}})
                    deadline = time.monotonic() + 20
                    while not (ROOT / "router-request").exists() and time.monotonic() < deadline:
                        if (ROOT / "router-abort").exists():
                            break
                        time.sleep(0.02)
                    if (ROOT / "router-abort").exists():
                        continue
                    if not (ROOT / "router-request").exists():
                        raise ValueError("relay did not forward the tool request")
                    answer = router_inventory()
                else:
                    answer = "reply:" + prompt
                emit(type="assistant", message={"content": [{"type": "text", "text": answer}]})
                emit(type="result", subtype="success", is_error=False, result=answer,
                     usage={"input_tokens": 11, "output_tokens": 3})
            else:
                raise ValueError("unexpected Claude input")


def relay_cli():
    prompt = relay_prompt(ARGS[-1])
    record("relay", prompt=prompt, cwd=os.getcwd(), strict="--strict-mcp-config" in ARGS,
           settingSources=option("--setting-sources"), session=option("--session-id") or option("--resume"))
    if CLI == "claude":
        answer = router_inventory() if prompt == "relay-06-router" else prompt + " reply"
        emit(type="assistant", message={"content": [{"type": "text", "text": answer}]})
    else:
        emit(event="message", role="assistant", text=prompt + " reply")
    if prompt.endswith("-hold"):
        # The relay owns teardown after its WebSocket disconnects.
        time.sleep(60)
        sys.exit(2)
    if CLI == "claude":
        emit(type="result", subtype="success", is_error=False, result=answer)
    else:
        emit(event="result", result={"conversation_id": "agy-fixture-06", "status": "SUCCESS"})


if __name__ == "__main__":
    record("launch")
    if CLI == "codex" and ARGS[:1] == ["exec"]:
        codex_exec()
    elif CLI == "codex":
        app_server()
    elif CLI == "claude" and option("--input-format") == "stream-json":
        claude_chat()
    elif CLI in ("claude", "agy"):
        relay_cli()
    else:
        sys.exit("unexpected CLI fixture name")
