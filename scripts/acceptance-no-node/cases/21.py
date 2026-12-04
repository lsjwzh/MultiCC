import sys
from pathlib import Path
from urllib.parse import urlencode

from harness import processes
from wire import WebSocket, json_response, write_json


FILE_COVERAGE = "file-read-scan-deny"
TERMINAL_COVERAGE = "terminal-resource"
OPS = "/api/system/ops-run"
PROJECT = "acceptance-21"
LINKED = "11111111-1111-4111-8111-111111111111"
UNLINKED = "22222222-2222-4222-8222-222222222222"
PROOF = "multicc-ops"


def prepare_resources(ctx):
    skill = ctx.home / ".agents" / "skills" / PROJECT / "SKILL.md"
    skill.parent.mkdir(parents=True)
    skill.write_text(f"---\nname: {PROJECT}\ndescription: resource fixture\n---\n", encoding="utf-8")

    project = ctx.home / ".claude" / "projects" / PROJECT
    histories = {ident: project / f"{ident}.jsonl" for ident in (LINKED, UNLINKED)}
    for ident, path in histories.items():
        state = "linked" if ident == LINKED else "unlinked"
        write_json(path, {
            "type": "user", "cwd": str(ctx.work), "message": {"content": f"resource fixture {state}"},
        })
    write_json(ctx.state / "sessions.json", [
        {"id": "browse-fixture", "cwd": str(ctx.work), "kind": "chat", "cli": "claude"},
        {"id": "history-linked", "cwd": str(ctx.work), "kind": "chat", "cli": "claude", "cliSessionId": LINKED},
    ])
    return skill, histories


def query_path(route, path):
    return route + "?" + urlencode({"path": str(path)})


def browse(ctx, sample):
    route = query_path("/api/files", ctx.work)
    denied = json_response(ctx, "GET", route, auth=False,
                           headers={"Host": "remote.example.invalid"}, status=403)
    ctx.require(denied["code"] == "AUTH_REQUIRED", "anonymous remote requests cannot browse host files")

    listing = json_response(ctx, "GET", route)
    entries = listing["files"]
    ctx.require(listing["path"] == str(ctx.work) and listing["parent"] == str(ctx.work.parent),
                "file listing returns the requested directory and its actual parent")
    ctx.require(entries[0] == {
        "name": "zz-dir", "isDir": True, "path": str(ctx.work / "zz-dir"), "size": None,
    }, "directories are listed before regular files")

    rows = {row["name"]: row for row in entries}
    ctx.require(rows["a.txt"]["size"] == 3 and rows["a.txt"]["isDir"] is False
                and rows[sample.name]["path"] == str(sample)
                and rows[sample.name]["size"] == sample.stat().st_size,
                "listing reports actual paths, types and byte sizes")
    names = list(rows)
    ctx.require(names.index("a.txt") < names.index("Banana.txt"), "file names use ICU collation")
    ctx.require(rows["dangling"]["size"] is None and rows["dangling"]["isDir"] is False,
                "listing preserves a dangling symbolic link with unknown size")
    ctx.require(json_response(ctx, "GET", "/api/files?session=browse-fixture") == listing,
                "legacy session record resolves to the same working directory and listing")
    home = json_response(ctx, "GET", query_path("/api/files", "~"))
    ctx.require(home["path"] == str(ctx.home), "tilde resolves to the isolated HOME")
    missing = json_response(ctx, "GET", query_path("/api/files", ctx.work / "missing"), status=400)
    ctx.require(missing["error"].startswith("ENOENT:"), "a missing directory reports ENOENT")


def start_ops(ctx, command):
    reply = json_response(ctx, "POST", OPS, {"command": command})
    ctx.require(reply["ok"] is True and bool(reply["job"]["id"]), "ops-run admits a real job with an ID")
    return reply["job"]


def ops_status(ctx, offset=0):
    return json_response(ctx, "GET", f"{OPS}?from={offset}")["job"]


def completed_ops(ctx, job):
    def finished():
        current = ops_status(ctx)
        return current if current and current["id"] == job["id"] and not current["running"] else None

    return ctx.wait(finished, f"ops-run job {job['id']} to finish", interval=0.2)


def start_long_ops(ctx):
    job = start_ops(ctx, '/bin/sleep 60 & pid=$!; printf "%s\\n" "$pid"; wait "$pid"')
    ctx.require(job["running"] is True, "the long-running job starts")

    def reported_pid():
        current = ops_status(ctx)
        if current and current["id"] == job["id"] and current["running"]:
            output = current["chunk"].strip()
            if output.isdecimal():
                return int(output)
        return None

    pid = ctx.wait(reported_pid, "the running shell to report its child PID", interval=0.2)
    child = processes().get(pid)
    args = child["args"].split() if child else []
    ctx.require(len(args) == 2 and Path(args[0]).name == "sleep" and args[1] == "60",
                "the reported PID belongs to the live sleep subprocess")
    ctx.event("ops-child-running", evidence=True, jobId=job["id"], pid=pid)
    return job, child


def wait_for_child_exit(ctx, child):
    pid = child["pid"]

    def exited():
        current = processes().get(pid)
        return current is None or current["args"] != child["args"] or "<defunct>" in current["args"]

    ctx.wait(exited, f"ops-run child PID {pid} to exit", interval=0.2)
    ctx.event("ops-child-exited", evidence=True, pid=pid)


def check_ops(ctx, proof):
    job = start_ops(ctx, 'printf multicc-ops > "$HOME/ops-proof" && /bin/cat "$HOME/ops-proof"')
    result = completed_ops(ctx, job)
    ctx.require(result["exitCode"] == 0 and result["chunk"] == PROOF,
                "ops-run reports this job's exact output and exit code")
    ctx.require(proof.read_bytes() == PROOF.encode("ascii"), "the command writes the same bytes to isolated HOME")
    suffix = ops_status(ctx, 7)
    ctx.require(suffix["id"] == job["id"] and suffix["chunk"] == "-ops",
                "from=7 returns the output suffix for the same job")

    invalid = json_response(ctx, "POST", OPS, {"command": "   "}, status=400)
    ctx.require(invalid["code"] == "INVALID_COMMAND" and ops_status(ctx)["id"] == job["id"],
                "a blank command is rejected without admitting another job")

    active, child = start_long_ops(ctx)
    busy = json_response(ctx, "POST", OPS, {"command": "printf busy"}, status=409)
    ctx.require(busy["code"] == "OPS_BUSY" and busy["job"]["id"] == active["id"],
                "a second submission reports the same running job as busy")
    stopped = json_response(ctx, "POST", OPS + "/stop", {})["job"]
    ctx.require(stopped["id"] == active["id"] and stopped["stopped"] is True,
                "stop acknowledges cancellation of the active job")
    ctx.require(completed_ops(ctx, active)["stopped"] is True, "the cancelled job reaches its stopped state")
    wait_for_child_exit(ctx, child)
    short = completed_ops(ctx, start_ops(ctx, "printf slot-released"))
    ctx.require(short["exitCode"] == 0 and short["chunk"] == "slot-released",
                "a new job runs after the cancelled job releases the slot")


def check_ops_restart(ctx, proof):
    _, child = start_long_ops(ctx)
    ctx.restart()
    wait_for_child_exit(ctx, child)
    ctx.require(json_response(ctx, "GET", OPS)["job"] is None, "the new Rust gateway has an empty job slot")
    ctx.require(proof.read_bytes() == PROOF.encode("ascii"), "the restarted gateway retains the same isolated HOME")
    short = completed_ops(ctx, start_ops(ctx, "printf after-restart"))
    ctx.require(short["exitCode"] == 0 and short["chunk"] == "after-restart",
                "ops-run accepts commands after gateway restart")


def check_resources(ctx, skill, histories):
    skills = json_response(ctx, "GET", "/api/agent-resources/skills")["skills"]
    ctx.require(any(row["name"] == PROJECT and row["path"] == str(skill)
                    and row["provider"] == "codex" and row["source"] == "shared" for row in skills),
                "resource listing discovers the actual shared skill under HOME")

    route = "/api/agent-resources/claude-sessions"
    sessions = json_response(ctx, "GET", route)["sessions"]
    rows = {row["id"]: row for row in sessions if row["project"] == PROJECT}
    ctx.require(set(rows) == set(histories), "two isolated Claude history files appear in the project")
    for ident, path in histories.items():
        row = rows[ident]
        ctx.require(row["size"] == path.stat().st_size and row["linked"] is (ident == LINKED),
                    f"Claude history {ident} has its actual size and session linkage")

    linked_path = histories[LINKED]
    linked_contents = linked_path.read_bytes()
    protected = json_response(ctx, "DELETE", f"{route}/{PROJECT}/{LINKED}", status=409)
    ctx.require("protected" in protected["error"] and linked_path.read_bytes() == linked_contents,
                "deleting a linked Claude history is denied and preserves its bytes")
    unlinked_path = histories[UNLINKED]
    unlinked_size = unlinked_path.stat().st_size
    unlinked_route = f"{route}/{PROJECT}/{UNLINKED}"
    deleted = json_response(ctx, "DELETE", unlinked_route)
    ctx.require(deleted["ok"] is True and deleted["freed"] == unlinked_size and not unlinked_path.exists(),
                "deleting the unlinked history frees its actual byte count")
    json_response(ctx, "DELETE", unlinked_route, status=404)


def check_install_status(ctx):
    agent = "/api/system/agent-install"
    tools = "/api/system/developer-tools"
    state = ctx.http("GET", agent)
    ctx.require(state.status == 200, "Agent installation status is available")
    headers = {key.lower(): value for key, value in state.headers.items()}
    mac = sys.platform == "darwin"
    details = state.json()
    ctx.require(headers.get("cache-control") == "no-store" and details["applicable"] is mac,
                "Agent status is uncached and reports platform applicability")

    developer = json_response(ctx, "GET", tools)
    ctx.require(developer["platform"] == sys.platform and isinstance(developer["gitWorks"], bool),
                "developer tools report the host platform and Git probe result")
    git_install = json_response(ctx, "GET", tools + "/install-git")
    ctx.require(git_install["state"] == "idle", "the Git installer starts idle")
    if mac:
        ctx.require(details["plan"]["action"] == "skip" and details["plan"]["reason"] == "disabled-by-env",
                    "the isolated startup disables macOS Agent installation")
    else:
        probe = ctx.command("21-git-probe", [
            "/bin/sh", "-c",
            'case "$(git --version 2>/dev/null)" in "git version "*) printf yes ;; *) printf no ;; esac',
        ])
        ctx.require(developer["gitWorks"] is (probe.strip() == "yes"),
                    "developer-tools Git status agrees with execution under isolated PATH")
        replace = json_response(ctx, "POST", agent + "/replace", {}, status=400)
        ctx.require(replace["error"] == "macOS only", "Agent replacement is unavailable on this platform")
        for suffix in ("install", "install-git"):
            rejected = json_response(ctx, "POST", f"{tools}/{suffix}", {}, status=400)
            ctx.require(rejected["code"] == "NOT_APPLICABLE", f"{suffix} is unavailable on this platform")


def check_async_scan(ctx):
    rejected = json_response(ctx, "POST", "/api/scan/run", {"path": "relative/path"}, status=400)
    ctx.require("error" in rejected, "relative scan path is rejected with 400")

    started = json_response(ctx, "POST", "/api/scan/run", {"path": str(ctx.work)}, status=202)
    job = started.get("job") or {}
    job_id = job.get("id")
    ctx.require(started.get("ok") is True and bool(job_id), "asynchronous scan accepted and returned a job id")

    def completed():
        status = json_response(ctx, "GET", "/api/scan/status")
        latest = status.get("latest") or {}
        if latest.get("id") == job_id and latest.get("state") == "completed":
            return latest
        return None

    done = ctx.wait(completed, "asynchronous workspace scan completes", timeout=10)
    ctx.require(done.get("scannedFiles", 0) >= 3 and done.get("scannedBytes", 0) >= 4,
                f"scan counted isolated fixture files: {done}")
    history = json_response(ctx, "GET", "/api/scan/history?limit=5")
    ctx.require(history.get("seq", 0) >= 1 and len(history.get("passes") or []) >= 1
                and history["passes"][0].get("scannedFiles", 0) >= 3,
                f"scan history recorded the completed pass: {history}")
    ctx.event("async-scan-progress", evidence=True, job=done, seq=history.get("seq"))


def check_interactive_pty(ctx):
    pty_bin = ctx.root / "pty-fixture"
    pty_bin.write_text(
        f"#!{sys.executable}\n"
        "import fcntl, signal, struct, sys, termios\n"
        "def show_size(*_):\n"
        "    try:\n"
        "        rows, cols = struct.unpack('HHHH', fcntl.ioctl(sys.stdout.fileno(), termios.TIOCGWINSZ, b'\\x00'*8))[:2]\n"
        "        sys.stdout.write(f'RESIZED:{cols}x{rows}\\r\\n')\n"
        "        sys.stdout.flush()\n"
        "    except OSError:\n"
        "        pass\n"
        "signal.signal(signal.SIGWINCH, show_size)\n"
        "sys.stdout.write('PTY_READY\\r\\n')\n"
        "sys.stdout.flush()\n"
        "for line in sys.stdin:\n"
        "    text = line.strip()\n"
        "    if text == 'QUIT':\n"
        "        break\n"
        "    sys.stdout.write(f'ECHO:{text}\\r\\n')\n"
        "    sys.stdout.flush()\n",
        encoding="utf-8",
    )
    pty_bin.chmod(0o700)
    ctx.expose("claude", pty_bin)

    sessions_path = ctx.state / "sessions.json"
    sessions = json_response(ctx, "GET", "/api/sessions")
    existing = sessions if isinstance(sessions, list) else sessions.get("sessions", [])
    rows = [s for s in existing if s.get("id") != "pty-21"]
    rows.append({"id": "pty-21", "kind": "terminal", "cli": "claude", "cwd": str(ctx.work)})
    write_json(sessions_path, rows)
    ctx.restart()

    output = []
    with WebSocket(ctx, "/?" + urlencode({"id": "pty-21"}),
                   headers={"X-Access-Token": ctx.token}, label="21-interactive-pty") as ws:
        hello = ws.until("session_id")
        ctx.require(hello.get("id") == "pty-21", f"terminal WS identified session: {hello}")

        def collect_until(needle):
            for _ in range(64):
                if needle in "".join(output):
                    return True
                frame = ws.receive()
                if frame.get("type") in ("snapshot", "output"):
                    output.append(frame.get("data", ""))
                elif frame.get("type") in ("exit", "__closed__"):
                    return needle in "".join(output)
            return needle in "".join(output)

        ctx.require(collect_until("PTY_READY"), f"PTY emitted ready banner: {output}")
        ws.send({"type": "input", "data": "HELLO_21\r"})
        ctx.require(collect_until("ECHO:HELLO_21"), f"PTY echoed interactive input: {output}")
        ws.send({"type": "resize", "cols": 120, "rows": 40})
        ctx.require(collect_until("RESIZED:120x40"), f"PTY received resize signal: {output}")
        ws.send({"type": "stop"})
        exited = ws.until("exit")
        ctx.require(exited.get("type") == "exit", f"PTY reported exit after stop: {exited}")
    ctx.event("interactive-pty", evidence=True, output="".join(output)[-400:])


def run(ctx):
    skill, histories = prepare_resources(ctx)
    sample = ctx.work / "sample file.txt"
    sample.write_bytes(b"file fixture\n\x00")
    (ctx.work / "a.txt").write_bytes(b"ABC")
    (ctx.work / "Banana.txt").write_bytes(b"B")
    (ctx.work / "zz-dir").mkdir()
    (ctx.work / "dangling").symlink_to(ctx.work / "missing")
    agent = ctx.home / "agent-install"
    ctx.gateway(env={
        "MULTICC_AGENT_AUTO_INSTALL": "0",
        "MULTICC_AGENT_APP": str(agent / "MultiCC Agent.app"),
        "MULTICC_AGENT_DIR": str(agent / "state"),
        "MULTICC_AGENT_LINK": str(agent / "client"),
        "MULTICC_AGENT_PLIST": str(agent / "agent.plist"),
        "MULTICC_AGENT_NO_LAUNCHCTL": "1",
    })

    with ctx.case(FILE_COVERAGE):
        browse(ctx, sample)
    with ctx.case("download-and-deny", covers=[FILE_COVERAGE]):
        data = ctx.http("GET", query_path("/api/download", sample))
        ctx.require(data.status == 200 and data.content == sample.read_bytes(), "download returns exact file bytes")
        json_response(ctx, "GET", query_path("/api/download", ctx.work), status=400)

    proof = ctx.home / "ops-proof"
    with ctx.case(TERMINAL_COVERAGE):
        check_ops(ctx, proof)
    with ctx.case("ops-run-restart", covers=[TERMINAL_COVERAGE]):
        check_ops_restart(ctx, proof)
    with ctx.case("agent-skill-and-history", covers=[TERMINAL_COVERAGE]):
        check_resources(ctx, skill, histories)
    with ctx.case("agent-and-developer-tools-status", covers=[TERMINAL_COVERAGE]):
        check_install_status(ctx)

    with ctx.case("asynchronous-scan-progress", covers=[FILE_COVERAGE]):
        check_async_scan(ctx)
    with ctx.case("interactive-pty", covers=[TERMINAL_COVERAGE]):
        check_interactive_pty(ctx)
    if sys.platform == "darwin":
        with ctx.case("macos-install-side-effects", covers=[TERMINAL_COVERAGE]):
            ctx.block("缺少可验证真实安装和 launchctl 副作用的专用 macOS 隔离环境")
