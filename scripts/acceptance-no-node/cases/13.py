"""Accounts on the standalone gateway, with loopback vendor dependencies."""

import base64
from collections import Counter
from contextlib import contextmanager
import hashlib
from http import client, server
import json
from pathlib import Path
import re
import secrets
import shlex
import shutil
import ssl
import subprocess
import tempfile
import threading
import time
from urllib.parse import parse_qs, urlencode, urlsplit

from harness import HOST_ERRORS
from wire import mock_json, write_json


CODEX_ACCOUNTS = "/api/codex/accounts"
TOKEN_HOST = "auth.openai.com"
USAGE_HOST = "chatgpt.com"
LIMIT = 1024 * 1024


def product_request(ctx, method, path, body=None, *, status=200, callback_port=None):
    # The ordinary evidence recorder saves headers and bodies. Keep callback
    # codes, state, nonce, bearer credentials and unexpected error bodies out.
    headers = {} if callback_port is not None else {"X-Access-Token": ctx.token}
    if body is not None:
        headers["Content-Type"] = "application/json"
        body = json.dumps(body).encode("utf-8")
    route = path.split("?", 1)[0]
    connection = client.HTTPConnection(
        "127.0.0.1", ctx.port if callback_port is None else callback_port, timeout=10
    )
    try:
        connection.request(method, path, body=body, headers=headers)
        reply = connection.getresponse()
        content = reply.read(LIMIT + 1)
        received = reply.status
    finally:
        connection.close()
    ctx.event("account-http", evidence=True, method=method, route=route, status=received)
    if received == 503 and len(content) <= LIMIT:
        try:
            refusal = json.loads(content)
        except ValueError:
            refusal = None
        code = refusal.get("code") if isinstance(refusal, dict) else None
        if isinstance(code, str) and code in HOST_ERRORS:
            ctx.block(f"{method} {route} requires the compatibility host ({code})")
    ctx.require(received == status and len(content) <= LIMIT,
                f"{method} {route} replied {received}, expected {status} with a bounded body")
    return json.loads(content) if callback_port is None else None


def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def jwt_for_fixture(email, account, expires):
    payload = {"email": email, "exp": expires,
               "https://api.openai.com/auth": {"chatgpt_account_id": account}}
    return ".".join((b64url(b'{"alg":"none"}'), b64url(json.dumps(payload).encode()), ""))


class Vendor:
    def __init__(self):
        self.lock = threading.Lock()
        self.grants = {}
        self.calls = Counter()
        self.homes = {}
        self.sensitive = set()
        self.refusal_detail = secrets.token_hex(20)
        self.sensitive.add(self.refusal_detail)
        self.initial = {}
        self.rotated = {}
        for name in ("alpha", "bravo", "global"):
            email = f"{name}@example.invalid"
            account = f"fixture-{name}"
            expires = int(time.time()) + (86400 if name == "global" else 600)
            self.initial[name] = self.token_pair(email, account, expires)
            if name == "alpha":
                self.rotated[name] = self.token_pair(email, account, expires + 86400)

    def token_pair(self, email, account, expires):
        pair = {"access_token": jwt_for_fixture(email, account, expires),
                "refresh_token": secrets.token_hex(24),
                "id_token": jwt_for_fixture(email, account, expires + 5)}
        self.sensitive.update(pair.values())
        return pair

    def auth_document(self, name, *, rotated=False):
        pair = (self.rotated if rotated else self.initial)[name]
        return {"auth_mode": "chatgpt", "OPENAI_API_KEY": None,
                "tokens": {**pair, "account_id": f"fixture-{name}"}}

    def grant(self, expected, name, *, denied=False):
        code = secrets.token_hex(24)
        with self.lock:
            self.sensitive.update((code, expected["state"]))
            self.grants[code] = (expected, name, denied)
        return code

    def count(self, key):
        with self.lock:
            return self.calls[key]

    def secrets(self):
        with self.lock:
            return tuple(self.sensitive)

    def exchange(self, form):
        code = form.get("code", [""])[0]
        verifier = form.get("code_verifier", [""])[0]
        proof = b64url(hashlib.sha256(verifier.encode()).digest())
        with self.lock:
            self.calls["token-requests"] += 1
            grant = self.grants.get(code)
            if grant is None:
                return 400, {"error": "invalid_grant"}
            expected, name, denied = grant
            if (not verifier or form.get("grant_type") != ["authorization_code"]
                    or form.get("client_id") != [expected["client_id"]]
                    or form.get("redirect_uri") != [expected["redirect_uri"]]
                    or proof != expected["code_challenge"]):
                return 400, {"error": "invalid_grant"}
            self.sensitive.add(verifier)
            del self.grants[code]
            if denied:
                self.calls["authorization-denied"] += 1
                return 400, {"error": "invalid_grant", "error_description": self.refusal_detail}
            self.calls[f"authorization-{name}"] += 1
            return 200, self.initial[name]

    def usage(self, bearer, account):
        with self.lock:
            for name in self.initial:
                if account != f"fixture-{name}":
                    continue
                if bearer == "Bearer " + self.initial[name]["access_token"]:
                    self.calls[f"usage-{name}"] += 1
                    break
                if name in self.rotated and bearer == "Bearer " + self.rotated[name]["access_token"]:
                    self.calls[f"usage-{name}-rotated"] += 1
                    break
            else:
                return 401, {"error": "invalid_token"}
        return 200, {"plan_type": "plus", "rate_limit": {
            "primary_window": {"used_percent": 9, "limit_window_seconds": 18000},
            "secondary_window": {"used_percent": 11, "limit_window_seconds": 604800},
        }}

    def renew(self, request):
        try:
            length = int(request.headers.get("Content-Length", "0"))
            if request.command != "POST" or request.path != "/renew" or not 0 < length <= LIMIT:
                return mock_json(request, {"error": "invalid_request"}, status=400)
            tokens = json.loads(request.rfile.read(length))["tokens"]
        except (TypeError, ValueError, KeyError):
            return mock_json(request, {"error": "invalid_request"}, status=400)
        account_home = request.headers.get("X-Fixture-Account-Home")
        with self.lock:
            for name in ("alpha", "bravo"):
                if (tokens == self.auth_document(name)["tokens"]
                        and account_home == self.homes.get(name)):
                    self.calls[f"refresh-{name}"] += 1
                    break
            else:
                name = None
                self.calls["unexpected-refresh"] += 1
        if name == "alpha":
            return mock_json(request, self.auth_document(name, rotated=True))
        return mock_json(request, {"error": "invalid_grant"}, status=401)


def certificates(ctx, openssl, directory):
    ca_conf = directory / "ca.conf"
    ca_conf.write_text(
        "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n"
        "[dn]\nCN=MultiCC Acceptance Test CA\n"
        "[ext]\nbasicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n",
        encoding="ascii",
    )
    leaf_conf = directory / "leaf.conf"
    leaf_conf.write_text(
        "[req]\nprompt=no\ndistinguished_name=dn\n"
        "[dn]\nCN=auth.openai.com\n"
        "[ext]\nbasicConstraints=critical,CA:FALSE\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
        "extendedKeyUsage=serverAuth\nsubjectAltName=DNS:auth.openai.com,DNS:chatgpt.com\n",
        encoding="ascii",
    )
    ca, ca_key = directory / "ca.pem", directory / "ca.key"
    leaf, key, csr = directory / "leaf.pem", directory / "leaf.key", directory / "leaf.csr"
    for args in (
        ["req", "-new", "-x509", "-newkey", "rsa:2048", "-nodes", "-sha256", "-days", "2",
         "-config", ca_conf, "-keyout", ca_key, "-out", ca],
        ["req", "-new", "-newkey", "rsa:2048", "-nodes", "-sha256",
         "-config", leaf_conf, "-keyout", key, "-out", csr],
        ["x509", "-req", "-in", csr, "-CA", ca, "-CAkey", ca_key, "-CAcreateserial",
         "-days", "2", "-sha256", "-extfile", leaf_conf, "-extensions", "ext", "-out", leaf],
    ):
        result = subprocess.run([openssl, *args], cwd=directory, env=ctx.env,
                                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, timeout=20, check=False)
        if result.returncode != 0:
            ctx.block("OpenSSL 未能生成验收所需的临时 OAuth TLS 证书")
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(leaf, key)
    return ca, tls


@contextmanager
def oauth_proxy(ctx, vendor, openssl):
    """An HTTPS CONNECT fixture that terminates only the two local mock origins."""

    class Quiet(server.BaseHTTPRequestHandler):
        def log_message(self, *_):
            pass

    class OAuth(Quiet):
        def do_POST(self):
            try:
                length = int(self.headers.get("Content-Length", "0"))
                host = self.headers.get("Host", "").split(":", 1)[0]
                if (self.path != "/oauth/token" or host != TOKEN_HOST
                        or not 0 < length <= LIMIT):
                    return mock_json(self, {"error": "invalid_request"}, status=400)
                form = parse_qs(self.rfile.read(length).decode(), max_num_fields=16)
            except (UnicodeError, ValueError):
                return mock_json(self, {"error": "invalid_request"}, status=400)
            status, body = vendor.exchange(form)
            mock_json(self, body, status=status)

        def do_GET(self):
            host = self.headers.get("Host", "").split(":", 1)[0]
            if self.path != "/backend-api/wham/usage" or host != USAGE_HOST:
                return mock_json(self, {"error": "not_found"}, status=404)
            status, body = vendor.usage(self.headers.get("Authorization"),
                                        self.headers.get("ChatGPT-Account-Id"))
            mock_json(self, body, status=status)

    class Connect(Quiet):
        protocol_version = "HTTP/1.1"

        def do_CONNECT(self):
            self.close_connection = True
            if self.path not in {TOKEN_HOST + ":443", USAGE_HOST + ":443"}:
                self.send_error(403)
                return
            self.connection.settimeout(10)
            self.send_response_only(200, "Connection Established")
            self.end_headers()
            self.wfile.flush()
            try:
                with tls.wrap_socket(self.connection, server_side=True) as connection:
                    OAuth(connection, self.client_address, self.server)
            except OSError:
                pass

    with tempfile.TemporaryDirectory(prefix="account-oauth-tls-", dir=ctx.root) as directory:
        ca, tls = certificates(ctx, openssl, Path(directory))
        with server.ThreadingHTTPServer(("127.0.0.1", 0), Connect) as listener:
            thread = threading.Thread(target=listener.serve_forever, daemon=True)
            thread.start()
            try:
                yield f"http://127.0.0.1:{listener.server_port}", ca
            finally:
                listener.shutdown()
                thread.join(timeout=5)


def codex_fixture(ctx, curl, url):
    # Only impersonate the external vendor CLI. The gateway chooses CODEX_HOME,
    # supervises this process, and must observe a new credential from its disk.
    binary = ctx.work / "codex-account-fixture"
    binary.write_text(fr"""#!/bin/sh
if [ "$1" = "--version" ]; then
    printf '%s\n' 'codex-cli 0.120.0'
    exit 0
fi
[ "$1" = login ] && [ "$2" = status ] || exit 9
[ -n "$CODEX_HOME" ] && [ -f "$CODEX_HOME/auth.json" ] || exit 8
umask 077
temp="$CODEX_HOME/auth.json.renew.$$"
trap '/bin/rm -f "$temp"' EXIT
code=$({shlex.quote(curl)} --disable --silent --noproxy '*' --max-time 6 \
    --output "$temp" --write-out '%{{http_code}}' \
    --header 'Content-Type: application/json' \
    --header "X-Fixture-Account-Home: $CODEX_HOME" \
    --data-binary "@$CODEX_HOME/auth.json" {shlex.quote(url + '/renew')}) || exit 7
case "$code" in
    200) /bin/mv -f "$temp" "$CODEX_HOME/auth.json" ;;
    401) printf '%s\n' 'refresh token was already used' >&2; exit 1 ;;
    *) exit 6 ;;
esac
""", encoding="utf-8")
    binary.chmod(0o700)
    return binary


def agy_fixture(ctx):
    # Preserve the existing AGY CLI-side login protocol scenario.
    binary = ctx.work / "agy-account-fixture"
    binary.write_text(r"""#!/bin/sh
[ "$1" = acp ] && [ "$2" = --login ] || exit 7
printf '%s\n' 'https://accounts.google.com/o/oauth2/auth?client_id=fixture-client&state=fixture-state'
IFS= read -r callback
[ "$callback" = 'https://antigravity.google/oauth-callback?code=fixture-authorization' ] || exit 3
umask 077
mkdir -p "$HOME/.gemini"
printf '%s\n' '{"active":"agy@example.invalid"}' > "$HOME/.gemini/google_accounts.json"
printf '%s\n' '{"access_token":"synthetic-agy-access"}' > "$HOME/.gemini/oauth_creds.json"
""", encoding="utf-8")
    binary.chmod(0o700)
    return binary


def agy_login_isolation(ctx):
    route = "/api/agy/accounts"
    first = product_request(ctx, "POST", route, {"label": "Acceptance AGY first"})["created"]["id"]
    second = product_request(ctx, "POST", route, {"label": "Acceptance AGY second"})["created"]["id"]
    ctx.require(first != second, "AGY created distinct isolated accounts")
    path = f"{route}/{first}/remote-login"
    pending = product_request(ctx, "POST", path, {})
    ctx.require(pending["state"] == "pending" and "fixture-client" in pending["oauthUrl"],
                "AGY obtained an authorization URL from the local vendor CLI")
    product_request(ctx, "POST", path + "-callback",
                    {"callback": "https://antigravity.google/oauth-callback?code=fixture-authorization"})

    def settled():
        row = product_request(ctx, "GET", path + "-status")
        return row if row["state"] != "pending" else None

    reply = ctx.wait(settled, "local AGY account authorization", timeout=15, interval=0.2)
    ctx.require(reply["state"] == "complete" and reply["email"] == "agy@example.invalid",
                "AGY delivered the callback to the isolated vendor process")
    ctx.restart()
    rows = {row["id"]: row for row in product_request(ctx, "GET", route)["accounts"]}
    ctx.require(rows[first]["loggedIn"] and not rows[second]["loggedIn"],
                "the AGY login survived restart without populating the second account")
    product_request(ctx, "DELETE", f"{route}/{first}")
    rows = {row["id"] for row in product_request(ctx, "GET", route)["accounts"]}
    ctx.require(first not in rows and second in rows, "AGY deletion is account-local")


def auth_path(ctx, account):
    return ctx.home / ".multicc/official-accounts/codex" / account / "auth.json"


def authorization(ctx, reply):
    if reply.get("loginError") == "登录回调端口已被占用":
        ctx.block("Codex 登录所需的两个回环回调端口 1455、1457 均被占用")
    url = urlsplit(reply["oauthUrl"])
    params = {key: values[0] for key, values in parse_qs(url.query).items()}
    redirect = urlsplit(params["redirect_uri"])
    ctx.require(url.scheme == "https" and url.hostname == TOKEN_HOST
                and url.path == "/oauth/authorize" and params["response_type"] == "code"
                and params["code_challenge_method"] == "S256"
                and len(params["code_challenge"]) == 43 and bool(params["state"])
                and redirect.scheme == "http" and redirect.hostname == "127.0.0.1"
                and redirect.path == "/auth/callback" and redirect.port is not None,
                "Codex issued a PKCE authorization URL for its bound loopback listener")
    return params, redirect


def login_status(ctx, account):
    return product_request(ctx, "GET", f"{CODEX_ACCOUNTS}/{account}/login-status")


def finish_login(ctx, account):
    def settled():
        row = login_status(ctx, account)
        return row if row["state"] in {"complete", "error"} else None
    return ctx.wait(settled, "Codex OAuth exchange to settle", timeout=20, interval=0.2)


def paste(ctx, account, code, state, *, status=200):
    return product_request(ctx, "POST", f"{CODEX_ACCOUNTS}/{account}/login-callback",
                           {"callback": f"{code}#{state}"}, status=status)


def by_id(ctx):
    return {row["id"]: row for row in product_request(ctx, "GET", CODEX_ACCOUNTS)["accounts"]}


def login_isolation(ctx, vendor):
    alpha = product_request(ctx, "POST", CODEX_ACCOUNTS, {"label": "Acceptance alpha"}, status=201)
    first = alpha["accountId"]
    ctx.require(re.fullmatch(r"[a-f0-9]{16}", first) is not None, "the first account has a store ID")
    expected, redirect = authorization(ctx, alpha)
    code = vendor.grant(expected, "alpha")
    before = vendor.count("token-requests")
    refusal = paste(ctx, first, code, "wrong-state", status=400)
    ctx.require(refusal["ok"] is False and login_status(ctx, first)["state"] == "pending"
                and vendor.count("token-requests") == before and not auth_path(ctx, first).exists(),
                "an invalid state leaves the pending flow and credential store untouched")
    callback = urlencode({"code": code, "state": expected["state"]})
    product_request(ctx, "GET", f"{redirect.path}?{callback}", callback_port=redirect.port)
    ctx.require(finish_login(ctx, first)["state"] == "complete"
                and vendor.count("authorization-alpha") == 1,
                "browser callback used the real token endpoint and passed its PKCE check")
    replay = paste(ctx, first, code, expected["state"])
    ctx.require(replay["accepted"] is False and vendor.count("authorization-alpha") == 1,
                "replaying a completed grant does not exchange the code a second time")

    bravo = product_request(ctx, "POST", CODEX_ACCOUNTS, {"label": "Acceptance bravo"}, status=201)
    second = bravo["accountId"]
    ctx.require(re.fullmatch(r"[a-f0-9]{16}", second) is not None and first != second,
                "the second account has a distinct store ID")
    product_request(ctx, "POST", f"{CODEX_ACCOUNTS}/{second}/activate", status=409)
    pending = by_id(ctx)
    ctx.require(pending[first]["loggedIn"] is True and pending[second]["loggedIn"] is False,
                "an account cannot use credentials granted to another account")
    expected, _ = authorization(ctx, bravo)
    code = vendor.grant(expected, "bravo", denied=True)
    paste(ctx, second, code, expected["state"])
    rejected = finish_login(ctx, second)
    ctx.require(rejected["state"] == "error" and "HTTP 400" in rejected.get("error", "")
                and vendor.count("authorization-denied") == 1
                and not auth_path(ctx, second).exists(),
                "upstream refusal becomes an account error without creating credentials")

    relogin = product_request(ctx, "POST", f"{CODEX_ACCOUNTS}/{second}/relogin")
    expected, _ = authorization(ctx, relogin)
    code = vendor.grant(expected, "bravo")
    paste(ctx, second, code, expected["state"])
    ctx.require(finish_login(ctx, second)["state"] == "complete"
                and vendor.count("authorization-bravo") == 1,
                "a new grant after refusal can log in through the product paste route")
    for name, account in (("alpha", first), ("bravo", second)):
        actual = json.loads(auth_path(ctx, account).read_bytes())
        ctx.require(actual["tokens"] == vendor.auth_document(name)["tokens"],
                    f"{name} stored exactly its own mock credential")
    listing = by_id(ctx)
    ctx.require(listing[first]["accountExternalId"] == "fixture-alpha"
                and listing[second]["accountExternalId"] == "fixture-bravo"
                and not any(value in json.dumps(listing) for value in vendor.secrets()),
                "public account summaries distinguish identities and exclude OAuth credentials")
    selected = product_request(ctx, "POST", f"{CODEX_ACCOUNTS}/{first}/activate")
    ctx.require(selected["activeAccountId"] == first,
                "a completed account can become the selected official provider")
    return first, second


def refresh_and_restart(ctx, vendor, accounts, global_snapshot):
    first, second = accounts
    old_bravo = auth_path(ctx, second).read_bytes()
    with vendor.lock:
        vendor.homes = {"alpha": str(auth_path(ctx, first).parent),
                        "bravo": str(auth_path(ctx, second).parent)}
    ctx.restart()

    def refresh_status():
        rows = by_id(ctx)
        first_refresh = rows[first].get("refresh") or {}
        second_refresh = rows[second].get("refresh") or {}
        if first_refresh.get("lastOutcome") and second_refresh.get("lastOutcome"):
            return rows
        return None

    rows = ctx.wait(refresh_status, "startup credential refresh and provider rejection",
                    timeout=25, interval=0.2)
    ctx.require(rows[first]["refresh"]["lastOutcome"]["outcome"] == "refreshed"
                and vendor.count("refresh-alpha") == 1,
                "Rust startup refresh invoked the vendor in the selected account directory")
    ctx.require(rows[second]["refresh"]["lastOutcome"]["outcome"] == "needs-login"
                and vendor.count("refresh-bravo") == 1
                and vendor.count("unexpected-refresh") == 0
                and auth_path(ctx, second).read_bytes() == old_bravo,
                "the rejected rotation requests relogin and preserves the other account's file")
    new_alpha = auth_path(ctx, first).read_bytes()
    ctx.require(json.loads(new_alpha)["tokens"] == vendor.auth_document("alpha", rotated=True)["tokens"]
                and (ctx.home / ".codex/auth.json").read_bytes() == global_snapshot
                and rows[first]["active"] is True,
                "rotation persisted only in the matching mini-home and selection survived restart")

    used = vendor.count("usage-alpha-rotated")
    usage = product_request(ctx, "GET", f"/api/codex/subscription?account={first}")
    ctx.require(usage["status"] == "ok" and vendor.count("usage-alpha-rotated") > used,
                "subscription queried the vendor with the persisted rotated token and account ID")
    product_request(ctx, "DELETE", f"{CODEX_ACCOUNTS}/{second}")
    ctx.require(not auth_path(ctx, second).exists(), "deletion removed the rejected account credential")
    product_request(ctx, "GET", f"{CODEX_ACCOUNTS}/{second}/login-status", status=404)
    ctx.restart()
    rows = by_id(ctx)
    ctx.require(rows[first]["loggedIn"] is True and rows[first]["active"] is True
                and second not in rows and auth_path(ctx, first).read_bytes() == new_alpha,
                "rotation, account selection and deletion all survived a fresh process")


def no_credential_logs(ctx, vendor):
    needles = [secret.encode() for secret in vendor.secrets()]
    needles.extend((b"fixture-authorization", b"fixture-state", b"synthetic-agy-access"))
    logs = [path.read_bytes() for path in (ctx.trace, *ctx.root.glob("gateway-*.log"))]
    ctx.require(not any(needle in log for log in logs for needle in needles),
                "OAuth codes, PKCE values, tokens and upstream error details are absent from logs")


def run(ctx) -> None:
    openssl = shutil.which("openssl")
    curl = shutil.which("curl")
    if not openssl or not curl:
        ctx.block("账号验收需要 OpenSSL 和 curl，用于本机 TLS 模拟服务和供应商 CLI 夹具")
    vendor = Vendor()
    global_path = ctx.home / ".codex/auth.json"
    write_json(global_path, vendor.auth_document("global"))
    global_path.chmod(0o600)
    global_snapshot = global_path.read_bytes()
    accounts = None
    with ctx.fixture(vendor.renew) as renewal_url, oauth_proxy(ctx, vendor, openssl) as (proxy, ca):
        binary = codex_fixture(ctx, curl, renewal_url)
        env = {"HTTPS_PROXY": proxy, "HTTP_PROXY": proxy,
               "SSL_CERT_FILE": str(ca), "NODE_EXTRA_CA_CERTS": str(ca),
               "CLAUDE_OAUTH_AUTO_REFRESH": "0", "MULTICC_CODEX_BIN": str(binary),
               "MULTICC_AGY_BIN": str(agy_fixture(ctx))}
        with ctx.case("agy-login-isolation", covers=("oauth-login-isolation",)):
            ctx.gateway(env=env)
            agy_login_isolation(ctx)
            no_credential_logs(ctx, vendor)
        with ctx.case("oauth-login-isolation"):
            accounts = login_isolation(ctx, vendor)
            no_credential_logs(ctx, vendor)
        with ctx.case("credential-refresh-restart"):
            ctx.require(accounts is not None, "OAuth setup produced both accounts to refresh")
            refresh_and_restart(ctx, vendor, accounts, global_snapshot)
            no_credential_logs(ctx, vendor)
