"""Exercise ticket, vault and sharing routes without recording credentials."""

from http import client
import json
import secrets
from urllib.parse import quote, urlencode

from harness import Blocked, HOST_ERRORS, RESPONSE_LIMIT, Response
from wire import WebSocket, write_json


SESSION = "native"
CHAT_ROUTE = "/ws/chat"
VAULT = "/api/secrets"
SHARE_ROUTE = f"/api/sessions/{SESSION}/share"
REMOTE = {"Host": "access.example.invalid", "Accept": "application/json"}
AUDIT_FIELDS = {
    "version", "timestamp", "callId", "parentCallId", "operation", "phase", "outcome",
    "source", "sessionId", "turnId", "taskId", "names", "code", "exitCode", "status", "durationMs",
}


def _request(ctx, method, route, body=None, *, status=200, path=None, auth=True, headers=None):
    # The shared HTTP recorder saves payloads and headers. Here route is a
    # public template, while path can carry a private token.
    fields = {"Accept": "application/json"}
    if auth:
        fields["X-Access-Token"] = ctx.token
    fields.update(headers or {})
    if body is not None:
        fields["Content-Type"] = "application/json"
        body = json.dumps(body).encode("utf-8")
    connection = client.HTTPConnection("127.0.0.1", ctx.port, timeout=10)
    try:
        connection.request(method, path or route, body=body, headers=fields)
        reply = connection.getresponse()
        response = Response(reply.status, dict(reply.getheaders()), reply.read(RESPONSE_LIMIT + 1))
    except (OSError, client.HTTPException, ValueError) as error:
        raise AssertionError(f"{method} {route} failed ({type(error).__name__})") from None
    finally:
        connection.close()
    ctx.event("auth-http-status", evidence=True, method=method, route=route, status=response.status)
    ctx.require(len(response.content) <= RESPONSE_LIMIT, f"{method} {route} returned a bounded body")
    if response.status == 503:
        try:
            refusal = response.json()
        except ValueError:
            refusal = None
        code = refusal.get("code") if isinstance(refusal, dict) else None
        if isinstance(code, str) and code in HOST_ERRORS:
            ctx.block(f"{method} {route} requires the compatibility host ({code})")
    ctx.require(response.status == status, f"{method} {route} returned the expected HTTP {status}")
    return response


class _TicketEvidence:
    def __init__(self, ctx):
        self.ctx = ctx
        self.port = ctx.port

    def event(self, kind, *, evidence=False, **data):
        if kind == "ws-upgrade-response":
            fields = data["status"].split()
            code = fields[1] if len(fields) > 1 else ""
            status = int(code) if len(code) == 3 and code.isdecimal() else None
            self.ctx.event("ticket-ws-status", evidence=evidence, route=CHAT_ROUTE,
                           protocol=data["protocol"], status=status)
        elif kind == "ws-close":
            self.ctx.event("ticket-ws-close", evidence=evidence, route=CHAT_ROUTE,
                           protocol=data["protocol"], code=data["code"])

    def block(self, _reason):
        self.ctx.block("ticket WebSocket requires the compatibility host")


def _ticket_socket(ctx, url, label):
    try:
        return WebSocket(_TicketEvidence(ctx), url, headers=REMOTE, label=label)
    except Blocked:
        raise
    except Exception as error:
        # The client exception can include the raw rejection body and headers.
        raise AssertionError(f"ticket WebSocket upgrade failed ({type(error).__name__})") from None


def _assert_redacted(ctx, *sensitive):
    markers = [value.encode("utf-8") for value in sensitive]
    evidence = [ctx.trace, *ctx.root.glob("gateway-*.log"), *(ctx.root / "http").iterdir()]
    for path in evidence:
        if path.is_file():
            raw = path.read_bytes()
            ctx.require(all(marker not in raw for marker in markers),
                        f"{path.relative_to(ctx.root)} excludes the generated credential markers")


def _check_ticket(ctx):
    redirected = _request(ctx, "GET", "/metrics", status=302, headers=REMOTE, auth=False)
    location = next((v for k, v in redirected.headers.items() if k.lower() == "location"), "")
    ctx.require(location.startswith("/login"), "anonymous remote /metrics redirects to login")
    denied = _request(ctx, "GET", "/api/directories", status=403, headers=REMOTE, auth=False).json()
    ctx.require(denied["code"] == "AUTH_REQUIRED", "anonymous remote host receives auth denial")
    endpoint = "/api/auth/ws-ticket"
    request = {"path": f"{CHAT_ROUTE}?session={SESSION}"}
    denied = _request(ctx, "POST", endpoint, request, status=403, headers=REMOTE, auth=False).json()
    ctx.require(denied["code"] == "AUTH_REQUIRED", "an unauthenticated external client cannot mint a ticket")
    minted = _request(ctx, "POST", endpoint, request, headers=REMOTE).json()
    ticket = minted["ticket"]
    ctx.require(isinstance(ticket, str) and len(ticket) == 32
                and minted["path"] == CHAT_ROUTE and minted["expiresAt"] > 0,
                "an authenticated caller receives an expiring ticket bound to the chat route")
    url = CHAT_ROUTE + "?" + urlencode({"session": SESSION, "ticket": ticket})
    with _ticket_socket(ctx, url, "first-use") as first:
        ctx.require(first.until("system").get("session_id") == SESSION,
                    "the ticket redeems on the intended production socket")
    with _ticket_socket(ctx, url, "replay") as second:
        ctx.require(second.until("__closed__")["code"] == 4003, "the consumed ticket fails authentication on replay")
    _assert_redacted(ctx, ticket)


def _check_audit(ctx, path, expected, value, description):
    raw = path.read_text(encoding="utf-8")
    ctx.require(value not in raw and description not in raw,
                "native secret audit excludes vault values and request descriptions")
    rows = [json.loads(line) for line in raw.splitlines()]
    events = [row for row in rows if row.get("source") == "http"]
    ctx.require(len(events) == len(expected) * 2, "every vault HTTP call has two audit phases")
    seen = set()
    for (operation, names, outcome), start, end in zip(expected, events[::2], events[1::2]):
        call_id = start.get("callId")
        ctx.require(isinstance(call_id, str) and bool(call_id) and call_id not in seen
                    and end.get("callId") == call_id and start.get("phase") == "started"
                    and end.get("phase") == "completed", f"{operation} has one fresh paired callId")
        seen.add(call_id)
        ctx.require(all(set(event) <= AUDIT_FIELDS and event.get("operation") == operation
                        and isinstance(event.get("names"), list) and sorted(event["names"]) == sorted(names)
                        for event in (start, end))
                    and start.get("outcome") == "started" and end.get("outcome") == outcome,
                    f"{operation} records expected names and outcome in the HTTP audit")
    ctx.event("vault-audit-checked", evidence=True, path=str(path.relative_to(ctx.root)),
              operations=[operation for operation, _, _ in expected], records=len(events))


def _check_vault(ctx):
    old, new = "ACCEPTANCE_KEY", "ACCEPTANCE_RENAMED"
    value = "vault-fixture-" + secrets.token_hex(16)
    description = "vault-description-" + secrets.token_hex(16)
    denied = _request(ctx, "GET", VAULT, auth=False, headers=REMOTE, status=403).json()
    ctx.require(denied["code"] == "AUTH_REQUIRED", "an anonymous external request cannot list the vault")
    created = _request(ctx, "POST", VAULT, {"name": old, "value": value, "description": description}, status=201)
    entry = created.json()
    ctx.require(entry["ok"] is True and entry["entry"]["name"] == old and value not in created.text,
                "vault write returns metadata without exposing the value")
    metadata = _request(ctx, "GET", VAULT)
    ctx.require(any(row["name"] == old for row in metadata.json()) and value not in metadata.text,
                "ordinary vault metadata lists the key while hiding its value")
    rename = _request(ctx, "POST", f"{VAULT}/{old}/rename", {"to": new})
    ctx.require(rename.json()["entry"]["name"] == new and value not in rename.text, "vault rename succeeds")

    ctx.restart()
    metadata = _request(ctx, "GET", VAULT)
    names = {row["name"] for row in metadata.json()}
    ctx.require(new in names and old not in names and value not in metadata.text,
                "restart restores metadata under the new name with the value hidden")
    value_path = f"{VAULT}/{new}/value"
    revealed = _request(ctx, "GET", value_path).json()
    ctx.require(revealed["value"] == value, "explicit credential read survives restart")
    removed = _request(ctx, "DELETE", f"{VAULT}/{new}").json()
    ctx.require(removed["ok"] is True, "vault entry is deleted")
    _request(ctx, "GET", value_path, status=404)

    expected = [
        ("upsert", [old], "succeeded"), ("list", [], "succeeded"),
        ("rename", [old, new], "succeeded"), ("list", [], "succeeded"),
        ("reveal", [new], "succeeded"), ("remove", [new], "succeeded"),
        ("reveal", [new], "failed"),
    ]
    _check_audit(ctx, ctx.state / "logs" / "secret-audit.jsonl", expected, value, description)
    _assert_redacted(ctx, value, description)


def _create_share(ctx, *, password=None):
    body = {"access": "view"}
    if password is not None:
        body["password"] = password
    created = _request(ctx, "POST", SHARE_ROUTE, body).json()
    token = created["token"]
    ctx.require(created["ok"] is True and created["access"] == "view"
                and isinstance(token, str) and bool(token), "created a real scoped view-share token")
    return token


def _share_entry(ctx, token, headers, *, status=200):
    template = "/api/share/:token/entry"
    path = f"/api/share/{quote(token, safe='')}/entry"
    response = _request(ctx, "GET", template, path=path, headers=headers, auth=False, status=status)
    return response.json()


def _check_share(ctx):
    token = _create_share(ctx)
    password = "share-fixture-" + secrets.token_hex(16)
    protected = _create_share(ctx, password=password)
    denied = _share_entry(ctx, protected, REMOTE, status=401)
    ctx.require(denied["needPassword"] is True, "a password-protected share refuses anonymous entry")
    login = _request(ctx, "POST", "/api/share/:token/auth", {"password": password},
                     path=f"/api/share/{quote(protected, safe='')}/auth", headers=REMOTE, auth=False)
    cookie = next((value.split(";", 1)[0] for key, value in login.headers.items()
                   if key.lower() == "set-cookie"), "")
    ctx.require(cookie.startswith(f"multicc_share_{protected}=") and bool(cookie.partition("=")[2]),
                "password verification issues a cookie for that share")
    shared_headers = {**REMOTE, "Cookie": cookie}
    denied = _request(ctx, "GET", VAULT, auth=False, headers=shared_headers, status=403).json()
    ctx.require(denied["code"] == "AUTH_REQUIRED", "the view-share cookie grants no vault access")

    shares = [(token, REMOTE), (protected, shared_headers)]
    for share_token, headers in shares:
        entry = _share_entry(ctx, share_token, headers)
        ctx.require(entry["access"] == "view" and entry["sessionId"] == SESSION,
                    "share access is limited to the target session view")
    ctx.restart()
    for share_token, headers in shares:
        entry = _share_entry(ctx, share_token, headers)
        ctx.require(entry["access"] == "view" and entry["sessionId"] == SESSION,
                    "restart preserves the view and session binding")
        revoked = _request(ctx, "DELETE", SHARE_ROUTE + "/:token",
                           path=f"{SHARE_ROUTE}/{quote(share_token, safe='')}").json()
        ctx.require(revoked["ok"] is True, "the session's share is revoked through its owner route")
        _share_entry(ctx, share_token, headers, status=404)

    ctx.restart()
    for share_token, headers in shares:
        _share_entry(ctx, share_token, headers, status=404)
    _assert_redacted(ctx, token, protected, password, cookie.partition("=")[2])


def run(ctx):
    write_json(ctx.state / "sessions.json", [{"id": SESSION, "cwd": str(ctx.work), "kind": "chat",
                                              "type": "gateway", "cli": "claude"}])
    ctx.gateway()
    with ctx.case("auth-ticket-reject"):
        _check_ticket(ctx)
    with ctx.case("vault-write-restart"):
        _check_vault(ctx)
    with ctx.case("share-scope-revoke"):
        _check_share(ctx)
