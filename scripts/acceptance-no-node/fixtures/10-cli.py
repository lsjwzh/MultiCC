"""External Claude stream-json peer for the background delivery acceptance."""

import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener


HOME = Path(os.environ["HOME"])
MARKERS = (
    "10-direct-question", "10-task-question", "10-task-answer", "10-wrong-answer",
    "10-callback-nonce", "10-delay-nonce", "10-poll-nonce", "10-late-nonce",
    "10-detached-nonce", "10-withdrawn-nonce", "10-hold-ack", "10-outsider-read",
)


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None


OPENER = build_opener(ProxyHandler({}), NoRedirect())


def record(kind, **fields):
    with (HOME / "delivery-provider.jsonl").open("a", encoding="utf-8") as log:
        log.write(json.dumps({"kind": kind, "session": os.environ.get("MULTICC_SESSION_ID"),
                              "turn": os.environ.get("MULTICC_TURN_ID"), **fields}) + "\n")


def call(url, body, headers):
    address = urlsplit(url)
    if (address.scheme, address.hostname) != ("http", "127.0.0.1") or not address.port:
        raise ValueError("expected the isolated local gateway")
    request = Request(url, json.dumps(body).encode(), headers={"Content-Type": "application/json", **headers})
    try:
        with OPENER.open(request, timeout=8) as response:
            return response.status, json.load(response)
    except HTTPError as response:
        return response.code, json.load(response)


def router(tool, arguments):
    base = os.environ.get("MULTICC_BASE_URL")
    capability = os.environ.get("MULTICC_ROUTER_CAPABILITY")
    if not base or not capability:
        record("router-unavailable", tool=tool)
        return 0, {}
    status, reply = call(f"{base.rstrip('/')}/api/internal/router-tools/{tool}", {"arguments": arguments},
                         {"x-multicc-router-capability": capability})
    if reply.get("code") in ("tool_unavailable", "node_runtime_absent", "rust_backend_unavailable"):
        record("router-unavailable", tool=tool)
    return status, reply


def ask(direct):
    arguments = {"question": "Which workspace?", "options": ["local", "remote"]}
    if direct and not os.environ.get("MULTICC_ROUTER_CAPABILITY") and "--mcp-config" in sys.argv:
        config = json.loads(sys.argv[sys.argv.index("--mcp-config") + 1])
        question = config["mcpServers"].get("multicc_questions")
        if question and "url" in question:
            status, reply = call(question["url"], {
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "wait_for_user_answer", "arguments": arguments},
            }, question.get("headers", {}))
            recorded = "waiting_reply_signal_recorded" in json.dumps(reply)
            record("question-call", status=status, recorded=recorded)
            return status == 200 and recorded
    status, reply = router("wait_for_user_answer", arguments)
    recorded = reply.get("result", {}).get("status") == "waiting_reply_signal_recorded"
    record("question-call", status=status, recorded=recorded)
    return status == 200 and recorded


def detached(operation, label, version=None):
    arguments = {"operation_id": operation}
    if version is not None:
        arguments["acknowledge_version"] = version
    status, reply = router("detached_result", arguments)
    result = reply.get("result") or {}
    record("detached-call", label=label, status=status, code=reply.get("code"),
           operation=result.get("operation_id"), version=result.get("result_version"),
           notification=result.get("notification"), phase=result.get("status"),
           expected_output=(result.get("result") or {}).get("logTail") == "10-withdrawn-nonce",
           exit_code=(result.get("result") or {}).get("exitCode"))
    return result


def consume_ack():
    path = HOME / "delivery-ack.json"
    deadline = time.monotonic() + 24
    while not path.is_file() and time.monotonic() < deadline:
        time.sleep(0.05)
    if not path.is_file():
        return False
    operation = json.loads(path.read_text(encoding="utf-8"))["operation"]
    version = detached(operation, "owner-read").get("result_version")
    if not isinstance(version, str) or len(version) != 64:
        return False
    wrong = "0" * 64 if version != "0" * 64 else "1" * 64
    detached(operation, "wrong-version", wrong)
    detached(operation, "withdraw", version)
    detached(operation, "retry-withdraw", version)
    # Only this child inherits the live credential. Run outside the CLI writer
    # group so the real writer can exit before we check revocation.
    subprocess.Popen([sys.executable, __file__, "--check-retired-lease", operation],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                     start_new_session=True)
    return True


def emit(event):
    print(json.dumps(event), flush=True)


if sys.argv[1:2] == ["--check-retired-lease"]:
    deadline = time.monotonic() + 20
    gate = HOME / "delivery-ack-ended"
    while not gate.is_file() and time.monotonic() < deadline:
        time.sleep(0.05)
    status = 0
    while gate.is_file() and time.monotonic() < deadline:
        try:
            status, _ = router("detached_result", {"operation_id": sys.argv[2]})
        except (OSError, ValueError):
            break
        if status in (401, 403):
            break
        time.sleep(0.05)
    record("retired-router-lease", status=status)
    sys.exit(0)


for line in sys.stdin:
    event = json.loads(line)
    subtype = event.get("request", {}).get("subtype")
    if subtype in ("initialize", "interrupt"):
        emit({"type": "control_response", "response": {
            "subtype": "success", "request_id": event["request_id"],
        }})
    if event.get("type") != "user":
        continue
    blocks = event["message"]["content"]
    prompt = blocks if isinstance(blocks, str) else "".join(
        block.get("text", "") for block in blocks if block.get("type") == "text"
    )
    markers = [marker for marker in MARKERS if marker in prompt]
    record("provider-input", markers=markers)
    ok = True
    try:
        if prompt.rstrip().endswith(("10-direct-question", "10-task-question")):
            ok = ask(prompt.rstrip().endswith("10-direct-question"))
        elif prompt.rstrip().endswith("10-hold-ack"):
            ok = consume_ack()
        elif prompt.rstrip().endswith("10-outsider-read"):
            operation = json.loads((HOME / "delivery-ack.json").read_text(encoding="utf-8"))["operation"]
            detached(operation, "outsider-read")
    except (OSError, ValueError, KeyError, TypeError):
        record("fixture-protocol-error")
        ok = False
    if ok:
        emit({"type": "assistant", "message": {"content": [{"type": "text", "text": "fixture answer"}]}})
        emit({"type": "result", "subtype": "success", "is_error": False, "usage": {
            "input_tokens": 11, "output_tokens": 7,
        }})
    else:
        emit({"type": "result", "subtype": "error_during_execution", "is_error": True,
              "errors": ["fixture protocol unavailable"]})
