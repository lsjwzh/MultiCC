"""Isolated processes and evidence capture for product scenarios."""

from contextlib import contextmanager, ExitStack
from dataclasses import dataclass
import hashlib
from http import client, server
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import traceback

from scope import HOST_ROLES, HOST_TOOLS, ITEMS

RESPONSE_LIMIT = 8 * 1024 * 1024
HOST_ERRORS = {"node_runtime_absent", "rust_backend_unavailable", "NODE_RUNTIME_ABSENT"}
NODE_PROCESS = re.compile(r'(?:^|[/\s])(?:node(?:js)?(?:\.exe)?|npm(?:\.cmd)?|npx)(?=\s|$)')
BACKEND_SCRIPT = re.compile(r'(?:^|[/\s])(?:server\.js|standalone-(?:launcher|cli)\.js)(?=\s|$)')
LISTENING = re.compile(r"\[multicc-gateway\] listening on 127\.0\.0\.1:(\d+)")


class Blocked(Exception):
    pass


def atomic_json(path, value):
    pending = path.with_suffix(".tmp")
    pending.write_text(json.dumps(value, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    pending.replace(path)


def file_tail(path):
    with path.open("rb") as stream:
        stream.seek(max(0, path.stat().st_size - 512 * 1024))
        return stream.read().decode(errors="replace")


def sha256_stream(stream):
    digest = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        digest.update(chunk)
    return digest.hexdigest()


def sha256(path):
    with path.open("rb") as stream:
        return sha256_stream(stream)


def loopback_port():
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


@dataclass
class Response:
    status: int
    headers: dict
    content: bytes

    @property
    def text(self):
        return self.content.decode("utf-8", errors="replace")

    def json(self):
        return json.loads(self.content)


def processes():
    command = ["/bin/ps", "-axww", "-o", "pid=", "-o", "ppid=", "-o", "pgid=", "-o", "args="]
    result = subprocess.run(command, capture_output=True, text=True, errors="replace", timeout=4)
    if result.returncode:
        raise RuntimeError(f"{command!r}: {result.stderr}")
    entries = {}
    for line in result.stdout.splitlines():
        fields = line.split(maxsplit=3)
        if len(fields) == 4 and all(value.isdecimal() for value in fields[:3]):
            pid, parent, group = map(int, fields[:3])
            entries[pid] = {"pid": pid, "parent": parent, "group": group, "args": fields[3]}
    return entries


def _group_members(table, group):
    return {pid: row for pid, row in table.items()
            if row["group"] == group and "<defunct>" not in row["args"]}


def _owned_group(table, group, previous):
    members = _group_members(table, group)
    if any(pid in previous and previous[pid]["args"] == row["args"] for pid, row in members.items()):
        return members
    return {}


class Product:
    def __init__(self, ctx, name, command, cwd, env):
        self.ctx = ctx
        self.name = name
        self.log = ctx.root / f"{name}.log"
        self.known = set()
        self.observed = {}
        self.adopted_groups = {}
        self.monitor_errors = []
        self.done = threading.Event()
        command = ctx.sandbox(command)
        ctx.event("command-start", name=name, command=command, cwd=str(cwd),
                  log=self.log.name, environment={**env, "ACCESS_TOKEN": "[synthetic]"})
        with self.log.open("wb") as log:
            self.child = subprocess.Popen(command, cwd=cwd, env=env, stdin=subprocess.PIPE,
                                          stdout=log, stderr=subprocess.STDOUT)
        self.known.add(self.child.pid)
        self.monitor = threading.Thread(target=self._monitor, daemon=True)
        self.monitor.start()
        self.closed = False

    def _monitor(self):
        while not self.done.is_set():
            try:
                entries = processes()
                descendants = set(self.known)
                while True:
                    matched = {pid for pid, row in entries.items() if row["parent"] in descendants}
                    if matched <= descendants:
                        break
                    descendants |= matched
                self.known |= descendants
                for pid in descendants & entries.keys():
                    previous = self.observed.get(pid)
                    row = entries[pid]
                    if row != previous:
                        self.observed[pid] = row
                        self.ctx.event("product-process", name=self.name, **row)
            except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                self.monitor_errors.append(str(error))
            self.done.wait(0.05)

    def validate(self):
        blocked = [row for row in self.observed.copy().values()
                   if NODE_PROCESS.search(row["args"]) or BACKEND_SCRIPT.search(row["args"])
                   or re.search(r"(?<!\S)--node(?:[=\s]|$)", row["args"])]
        if blocked:
            raise AssertionError(f"{self.name} executed or requested a Node backend: {blocked}")
        if self.monitor_errors:
            raise AssertionError(f"{self.name} process observation failed: {self.monitor_errors[0]}")

    def adopt_detached(self, group, members):
        self.adopted_groups[group] = members
        self.observed.update(members)
        self.known.update(members)
        self.ctx.event("detached-process-adopted", evidence=True, name=self.name, group=group,
                       members=list(members.values()))

    def stop(self, *, require_clean=True, detached_group=None):
        if self.closed:
            return self.child.returncode
        self.closed = True
        signalled = None
        if self.child.poll() is None:
            self.child.stdin.close()
            try:
                self.child.wait(timeout=2)
            except subprocess.TimeoutExpired:
                self.child.terminate()
                signalled = "SIGTERM"
        try:
            code = self.child.wait(timeout=8)
        except subprocess.TimeoutExpired:
            self.child.kill()
            signalled = "SIGKILL"
            code = self.child.wait(timeout=4)
        finally:
            self.child.stdin.close()
            self.done.set()
            self.monitor.join(timeout=5)
        live = processes()
        remaining = []
        detached = []
        for group, prior in self.adopted_groups.items():
            if group == detached_group:
                continue
            owned = _owned_group(live, group, prior)
            if owned:
                remaining.extend(owned.values())
                try:
                    os.killpg(group, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                live = {pid: row for pid, row in live.items() if pid not in owned}
        for pid in sorted(self.known - {self.child.pid}):
            row = live.get(pid)
            prior = self.observed.get(pid, {})
            if row and row["args"] == prior.get("args") and "<defunct>" not in row["args"]:
                if row["group"] == detached_group:
                    detached.append(row)
                    continue
                remaining.append(row)
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        self.ctx.event("command-exit", name=self.name, exitCode=code,
                       signal=signalled, log=self.log.name, remaining=remaining)
        if detached_group is not None:
            self.ctx.event("detached-process-survived-gateway-stop", name=self.name,
                           group=detached_group, members=detached)
        self.validate()
        if require_clean and (code != 0 or remaining):
            raise AssertionError(f"{self.name} exit={code} residual processes={remaining}")
        return code


class Context:
    def __init__(self, root, config, here):
        self.root = root
        self.config = config
        self.item = config["item"]
        self.here = here
        (root / "http").mkdir()
        for name in ("home", "work", "state", "runtime", "bin", "tmp"):
            target = root / name
            target.mkdir()
            setattr(self, name, target)
        self.token = "acceptance-" + secrets.token_hex(16)
        self.env = {
            "HOME": str(self.home), "TMPDIR": str(self.tmp), "TMP": str(self.tmp),
            "XDG_CONFIG_HOME": str(self.home / ".config"),
            "XDG_CACHE_HOME": str(self.home / ".cache"),
            "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_STATE_HOME": str(self.home / ".local/state"),
            "PATH": str(self.bin), "LANG": "C", "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": str(self.home / ".gitconfig"),
            "GIT_TERMINAL_PROMPT": "0", "GIT_AUTHOR_NAME": "Acceptance Fixture",
            "GIT_COMMITTER_NAME": "Acceptance Fixture",
            "GIT_AUTHOR_EMAIL": "fixture@example.invalid", "GIT_COMMITTER_EMAIL": "fixture@example.invalid",
            "ACCESS_TOKEN": self.token, "HOST": "127.0.0.1",
            "MULTICC_DATA_DIR": str(self.state), "MULTICC_MEMORY_ROOT": str(self.state / "memories"),
            "MULTICC_ENV_FILE": str(self.root / "isolated.env"), "RUST_BACKTRACE": "1",
        }
        (root / "isolated.env").write_text(f"ACCESS_TOKEN={self.token}\n", encoding="utf-8")
        self.lock = threading.Lock()
        self.trace = root / "events.jsonl"
        self.trace.touch()
        self.cases = []
        self.active_case = None
        self.managed = []
        self.cleanup = ExitStack()
        self.port = None
        self.current_gateway = None
        self.gateway_env = {}
        self.gateway_starts = 0
        self.http_count = 0
        self.runtime_staged = False
        self._profile = None
        self.sequence = 0

    def event(self, kind, *, evidence=False, **data):
        with self.lock:
            self.sequence += 1
            row = {"time": time.time(), "sequence": self.sequence, "event": kind, **data}
            if self.active_case is not None:
                row["case"] = self.active_case["name"]
                if evidence:
                    row["observation"] = True
                    self.active_case["observations"] += 1
            with self.trace.open("a", encoding="utf-8") as stream:
                stream.write(json.dumps(row, ensure_ascii=False, default=str) + "\n")

    def require(self, condition, detail):
        if self.active_case is None:
            raise RuntimeError("assertions must run inside ctx.case")
        self.active_case["assertions"] += 1
        self.event("assertion", ok=bool(condition), detail=detail)
        if not condition:
            raise AssertionError(detail)

    def block(self, reason):
        raise Blocked(reason)

    @contextmanager
    def case(self, name, *, covers=None):
        if self.active_case or any(item["name"] == name for item in self.cases):
            raise RuntimeError(f"duplicate or nested case: {name}")
        coverage = list(covers if covers is not None else [name])
        if not coverage or set(coverage) - set(ITEMS[self.item][1]):
            raise RuntimeError(f"{name} has invalid coverage {coverage}; see scope.py")
        row = {"name": name, "covers": coverage, "status": "running", "assertions": 0,
               "observations": 0, "evidence": self.trace.name}
        self.cases.append(row)
        self.active_case = row
        self.event("case-start", covers=coverage)
        try:
            yield
            if not row["assertions"] or not row["observations"]:
                raise AssertionError("case must assert observed product behavior")
            row["status"] = "passed"
        except Blocked as error:
            row.update(status="blocked", reason=str(error))
        except Exception as error:
            row.update(status="failed", reason=str(error))
            self.event("exception", traceback=traceback.format_exc())
        finally:
            self.event("case-end", status=row["status"], reason=row.get("reason"))
            self.active_case = None

    def sandbox(self, command):
        if sys.platform != "darwin":
            return [str(arg) for arg in command]
        if self._profile is None:
            profile = """(version 1)
(allow default)
(deny network*)
(allow network-bind (local ip "localhost:*"))
(allow network-inbound (local ip "localhost:*"))
(allow network-outbound (remote ip "localhost:*"))
(deny process-exec (regex #"/(node|nodejs|npm|npx)([.]exe)?$"))
(deny file-write*)
(allow file-write* (subpath %s) (literal "/dev/null") (literal "/dev/tty") (literal "/dev/ptmx") (regex #"^/dev/ttys[0-9]+$"))
"""
            profile %= json.dumps(str(self.root))
            if self.item == "25":
                profile += ('(deny process-exec (literal "/usr/bin/pmset") '
                            '(literal "/usr/bin/security") (literal "/usr/bin/osascript"))\n')
            host_home = Path.home().resolve()
            if host_home != Path("/"):
                profile += f"(deny file-read-data (subpath {json.dumps(str(host_home))}))\n"
                paths = [self.root, Path(self.config["gateway"])]
                if self.config.get("desktop"):
                    desktop = Path(self.config["desktop"])
                    paths.append(next((path for path in desktop.parents if path.suffix == ".app"), desktop))
                for path in paths:
                    profile += f"(allow file-read-data (subpath {json.dumps(str(path))}))\n"
            self._profile = self.root / "product.sb"
            self._profile.write_text(profile, encoding="utf-8")
        return ["/usr/bin/sandbox-exec", "-f", str(self._profile), *map(str, command)]

    def expose(self, name, executable):
        executable = Path(executable).resolve()
        if not executable.is_relative_to(self.root) or "/" in name or NODE_PROCESS.search(name):
            raise ValueError("fixtures must expose a local executable with a non-Node name")
        if not executable.is_file() or not os.access(executable, os.X_OK):
            raise ValueError(f"fixture is not executable: {executable}")
        (self.bin / name).symlink_to(executable)
        self.event("fixture-executable", name=name, path=str(executable), sha256=sha256(executable))

    def spawn(self, name, command, *, cwd=None, env=None):
        self._check_env(env or {})
        effective = dict(self.env, **(env or {}))
        cwd = Path(cwd or self.work).resolve()
        if not cwd.is_relative_to(self.root):
            raise ValueError(f"product launch cwd must be within isolated workspace: {cwd}")
        if any(product.name == name for product in self.managed) or Path(name).name != name:
            raise ValueError(f"invalid or duplicate process log name: {name}")
        product = Product(self, name, command, cwd, effective)
        self.managed.append(product)
        return product

    def _check_env(self, env):
        fixed = {"HOME", "PATH", "HOST", "TMPDIR", "MULTICC_DATA_DIR", "MULTICC_MEMORY_ROOT",
                 "MULTICC_ENV_FILE", "MULTICC_GATEWAY_TEST_ROUTES", "MULTICC_POWER_FIXTURE_DIR", "MULTICC_NO_NODE",
                 "MULTICC_COMPAT_HOST", "NODE_OPTIONS", "NODE_PATH", "ELECTRON_RUN_AS_NODE"}
        # Item 25 uses the ordinary power routes with the native command
        # fixture enabled. No other item needs to enable the test switch.
        if self.item == "25" and env.get("MULTICC_GATEWAY_TEST_ROUTES") == "1":
            fixture = self.root / "25-power"
            if env.get("MULTICC_POWER_FIXTURE_DIR") == str(fixture) and fixture.resolve() == fixture:
                tools = [fixture / name for name in ("pmset", "security", "osascript", "multicc-agent")]
                if all(path.is_file() and not path.is_symlink() and os.access(path, os.X_OK) for path in tools):
                    fixed -= {"MULTICC_GATEWAY_TEST_ROUTES", "MULTICC_POWER_FIXTURE_DIR"}
        if fixed & env.keys():
            raise ValueError(f"cannot override the isolated host/config: {fixed & env.keys()}")

    def command(self, name, command, *, cwd=None, env=None, timeout=20, expected=0):
        self._check_env(env or {})
        cwd = Path(cwd or self.work).resolve()
        if not cwd.is_relative_to(self.root):
            raise ValueError(f"fixture command cwd must be isolated: {cwd}")
        log = self.root / f"{name}.log"
        command = self.sandbox(command)
        self.event("fixture-command", name=name, command=command, cwd=str(cwd), log=log.name)
        with log.open("xb") as stream:
            result = subprocess.run(command, cwd=cwd, env=dict(self.env, **(env or {})),
                                    stdin=subprocess.DEVNULL, stdout=stream,
                                    stderr=subprocess.STDOUT, timeout=timeout)
        self.event("fixture-exit", name=name, exitCode=result.returncode, log=log.name)
        if result.returncode != expected:
            raise AssertionError(f"{name} exited {result.returncode}, see {log}")
        return file_tail(log)

    def gateway(self, *, env=None):
        if self.current_gateway is not None:
            if env is not None:
                raise ValueError("set gateway environment before the first start")
            return self
        if env is not None:
            self.gateway_env = dict(env)
        if not self.runtime_staged:
            source = self.config.get("runtime")
            if source:
                stage = Path(source)
                for name in ("public", "plugins", "bin", "multicc-release.json"):
                    path = stage / name
                    target = self.runtime / name
                    if path.is_dir():
                        shutil.copytree(path, target)
                    elif path.is_file():
                        shutil.copy2(path, target)
            self.runtime_staged = True
        binary = Path(self.config["gateway"])
        if sha256(binary) != self.config["gatewayHash"]:
            raise AssertionError("gateway changed during the run")
        self.gateway_starts += 1
        command = [binary, "serve", "--cwd", self.runtime, "--no-node",
                   "--ephemeral-loopback", "--stdin-lifeline"]
        product = self.spawn(f"gateway-{self.gateway_starts}", command, cwd=self.runtime,
                             env=self.gateway_env)
        self.current_gateway = product

        def listen():
            if product.child.poll() is not None:
                self.block(f"gateway exited {product.child.returncode}: {file_tail(product.log)}")
            match = LISTENING.search(file_tail(product.log))
            if match:
                self.port = int(match.group(1))
                try:
                    response = self.http("GET", "/readyz", readiness=True)
                    return response.status == 200 and response.json().get("status") == "ready"
                except (ConnectionError, OSError, ValueError):
                    return False
            return False

        self.wait(listen, "isolated Rust gateway readiness", timeout=15, unavailable=True)
        return self

    def restart(self, *, detached_pid=None):
        if self.current_gateway is None:
            raise ValueError("start the gateway before restart")
        old = self.current_gateway
        owners = {}
        if detached_pid is not None:
            table = processes()
            leader = table.get(detached_pid)
            # Only the observed, product-owned detached wrapper's process
            # group can cross this restart. The new gateway monitor takes it over.
            if (not leader or detached_pid <= 1 or leader["group"] != detached_pid
                    or (leader["parent"] not in old.known and detached_pid not in old.known)
                    or "multicc-detached" not in leader["args"]):
                raise AssertionError("restart requires a live detached job group owned by this gateway")
            owners = _group_members(table, detached_pid)
        try:
            old.stop(detached_group=detached_pid)
            self.current_gateway = None
            self.port = None
            if detached_pid is not None:
                owners.update(_owned_group(processes(), detached_pid, owners))
            self.gateway()
            if detached_pid is not None:
                members = _owned_group(processes(), detached_pid, owners)
                if detached_pid not in members or members[detached_pid]["args"] != leader["args"]:
                    raise AssertionError("detached wrapper did not stay live through gateway restart")
                self.current_gateway.adopt_detached(detached_pid, members)
        except BaseException:
            if detached_pid is not None:
                replacement = self.current_gateway
                self.current_gateway = None
                self.port = None
                try:
                    members = _owned_group(processes(), detached_pid, owners)
                    if members:
                        try:
                            os.killpg(detached_pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                        self.event("detached-process-restart-cleanup", group=detached_pid,
                                   members=list(members.values()))
                        self.wait(lambda: not _owned_group(processes(), detached_pid, members),
                                  "owned detached group exits after failed restart", timeout=5)
                finally:
                    if replacement is not None and replacement is not old:
                        replacement.stop(require_clean=False)
            raise
        return self

    def http(self, method, path, body=None, *, headers=None, port=None, auth=True, readiness=False,
             timeout=10, allow_503=False):
        if not path.startswith("/") or path.startswith("//"):
            raise ValueError(f"expected a local HTTP origin path: {path!r}")
        port = port if port is not None else self.port
        if port is None:
            raise RuntimeError("start the gateway or specify a fixture port first")
        with self.lock:
            self.http_count += 1
            ref = f"http/{self.http_count:04d}"
        fields = {"X-Access-Token": self.token} if auth else {}
        fields.update(headers or {})
        if body is not None and not isinstance(body, (bytes, str)):
            fields.setdefault("Content-Type", "application/json")
            body = json.dumps(body, ensure_ascii=False).encode("utf-8")
        if isinstance(body, str):
            body = body.encode("utf-8")
        if body is not None:
            (self.root / f"{ref}.request").write_bytes(body)
        self.event("http-request", method=method, path=path, port=port, headers=fields,
                   body=f"{ref}.request" if body is not None else None)
        connection = client.HTTPConnection("127.0.0.1", port, timeout=timeout)
        try:
            connection.request(method, path, body=body, headers=fields)
            raw = connection.getresponse()
            content = raw.read(RESPONSE_LIMIT + 1)
            response = Response(raw.status, dict(raw.getheaders()), content)
        except (OSError, client.HTTPException) as error:
            self.event("http-error", method=method, path=path, error=str(error))
            raise
        finally:
            connection.close()
        (self.root / f"{ref}.response").write_bytes(content)
        self.event("http-response", evidence=not readiness, status=response.status,
                   headers=response.headers, body=f"{ref}.response", bytes=len(content))
        if len(content) > RESPONSE_LIMIT:
            raise AssertionError(f"{path} exceeded the evidence response limit")
        if response.status == 503 and not readiness:
            try:
                message = response.json()
            except ValueError:
                message = response.text[:500]
            if isinstance(message, dict) and message.get("code") in HOST_ERRORS:
                self.block(f"{method} {path} returned 503 {message}")
            if not allow_503:
                raise AssertionError(f"{method} {path} returned 503 {message}")
        return response

    def wait(self, check, description, *, timeout=10, unavailable=False, interval=0.05):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            result = check()
            if result:
                return result
            time.sleep(interval)
        self.event("wait-timeout", description=description, timeout=timeout)
        if unavailable:
            self.block(f"timed out waiting for {description}")
        raise AssertionError(f"timed out waiting for {description}")

    @contextmanager
    def fixture(self, handler, *, redact_headers=()):
        """Local HTTP fixture. Handler takes BaseHTTPRequestHandler."""
        ctx = self
        redacted = {header.lower() for header in redact_headers}

        class LoggedHandler(server.BaseHTTPRequestHandler):
            def serve_fixture(self):
                ctx.event("fixture-request", method=self.command, path=self.path,
                          headers={name: "[redacted]" if name.lower() in redacted else value
                                   for name, value in self.headers.items()})
                try:
                    handler(self)
                except Exception:
                    ctx.event("fixture-exception", traceback=traceback.format_exc())
                    self.send_error(500, "fixture handler failed")

            def log_message(self, format, *args):
                ctx.event("fixture-http", message=format % args)

            do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = serve_fixture

        with server.ThreadingHTTPServer(("127.0.0.1", 0), LoggedHandler) as listener:
            thread = threading.Thread(target=listener.serve_forever, daemon=True)
            thread.start()
            try:
                port = listener.server_address[1]
                self.event("fixture-listening", port=port)
                yield f"http://127.0.0.1:{port}"
            finally:
                listener.shutdown()
                thread.join(timeout=5)

    def _setup_host(self):
        resolved = {}
        for name in HOST_TOOLS:
            found = None
            if sys.platform == "darwin" and name == "git":
                for candidate, exec_path in (
                    (
                        "/Library/Developer/CommandLineTools/usr/bin/git",
                        "/Library/Developer/CommandLineTools/usr/libexec/git-core",
                    ),
                    (
                        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
                        "/Applications/Xcode.app/Contents/Developer/usr/libexec/git-core",
                    ),
                ):
                    if os.path.isfile(candidate) and os.access(candidate, os.X_OK):
                        found = candidate
                        if os.path.isdir(exec_path):
                            self.env["GIT_EXEC_PATH"] = exec_path
                        break
            if not found:
                found = shutil.which(name, path="/usr/bin:/bin:/usr/sbin:/sbin")
            if found:
                (self.bin / name).symlink_to(Path(found).resolve())
                resolved[name] = found
        for forbidden in ("node", "nodejs", "node.exe", "npm", "npx"):
            if shutil.which(forbidden, path=str(self.bin)):
                raise AssertionError(f"isolated PATH resolves {forbidden}")
        self.event("host-dependencies", tools=resolved, roles=HOST_ROLES, path=str(self.bin),
                   home=str(self.home), state=str(self.state))

    def run(self):
        def interrupted(signum, _frame):
            raise InterruptedError(f"worker interrupted by signal {signum}")

        signal.signal(signal.SIGTERM, interrupted)
        self.event("item-start", candidate=self.config["candidate"], cwd=os.getcwd())
        phase, reason = "cases", None
        try:
            self._setup_host()
            casefile = self.here / "cases" / f"{self.item}.py"
            if not casefile.is_file():
                self.block(f"缺少生产行为用例 {casefile.relative_to(self.here)}")
            with self.cleanup:
                spec = importlib.util.spec_from_file_location(f"case_{self.item}", casefile)
                module = importlib.util.module_from_spec(spec)
                spec.loader.exec_module(module)
                self.event("case-source", path=str(casefile), sha256=sha256(casefile))
                module.run(self)
        except Blocked as error:
            phase, reason = "prerequisite", str(error)
        except Exception as error:
            phase, reason = "case-load-or-execution", str(error)
            self.event("exception", traceback=traceback.format_exc())
        cleanup_errors = []
        for product in reversed(self.managed):
            try:
                product.stop(require_clean=phase == "cases" and any(
                    row["status"] == "passed" for row in self.cases))
            except Exception as error:
                cleanup_errors.append(str(error))
                self.event("cleanup-failure", process=product.name, traceback=traceback.format_exc())

        passed = set()
        for row in self.cases:
            if row["status"] == "passed":
                passed.update(row["covers"])
        missing = sorted(set(ITEMS[self.item][1]) - passed)
        if cleanup_errors or phase == "case-load-or-execution" or any(
                row["status"] == "failed" for row in self.cases):
            status = "failed"
        elif missing or not self.cases or phase != "cases" or any(
                row["status"] != "passed" for row in self.cases):
            status = "blocked"
        else:
            status = "passed"
        self.event("item-end", status=status, phase=phase, missing=missing, reason=reason,
                   cleanupErrors=cleanup_errors)
        atomic_json(self.root / "result.json", {
            "item": self.item, "status": status, "phase": phase, "reason": reason,
            "missing": missing, "cases": self.cases, "cleanupErrors": cleanup_errors,
            "log": str(self.trace),
        })
        return {"passed": 0, "failed": 1, "blocked": 2}[status]
