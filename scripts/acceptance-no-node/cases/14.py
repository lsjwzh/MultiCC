"""Check provider configuration, relay admission and quota on the standalone gateway."""

import base64
from contextlib import ExitStack
import json
from urllib.parse import quote, urlencode, urlsplit

from wire import json_response, mock_json, write_json


PROVIDERS = "/api/providers"
SHARES = "/api/provider-relay-shares"
REMOTE_HOST = "relay.example"
LENDER_HOST = "lender.fixture.invalid"
LENDER_PATH = "/claude-proxy/source/remote"
LENDER_MODELS = ("GET", LENDER_PATH + "/models")
LENDER_QUOTA = ("POST", LENDER_PATH + "/quota")
PROVIDER_KEY = "fixture-provider-key"
LENDER_KEY = "mcr1.abcdefghijklmnop.fixture-lender-token"
SHARE_SECRET = "fixture-relay-secret"
CONFIGURED_MODEL = "configured-only"
REMOTE_MODEL = "remote-model"
WRITE_COVERAGE = "provider-write-route"
RELAY_COVERAGE = "provider-relay-quota"


def provider_config(name, base_url, *, token=PROVIDER_KEY):
    return {
        "appType": "claude", "name": name, "baseUrl": base_url, "authToken": token,
        "model": CONFIGURED_MODEL, "apiFormat": "anthropic",
    }


def create_provider(ctx, config):
    provider = json_response(ctx, "POST", PROVIDERS, config)
    ctx.require(provider["ok"] is True and provider["appType"] == "claude"
                and isinstance(provider["id"], str) and bool(provider["id"]),
                "the gateway persisted a Claude provider with an ID")
    return quote(provider["id"], safe="")


def listed_provider(ctx, ident):
    catalog = ctx.http("GET", PROVIDERS + "?appType=claude&cli=claude&poll=1")
    ctx.require(catalog.status == 200 and PROVIDER_KEY not in catalog.text and LENDER_KEY not in catalog.text,
                "the provider list is readable and hides complete upstream credentials")
    values = catalog.json()
    rows = values if isinstance(values, list) else values["providers"]
    matches = [row for row in rows if quote(str(row["id"]), safe="") == ident]
    ctx.require(len(matches) == 1, "the catalog exposes one row for the saved provider ID")
    return matches[0]


def live_catalog_handler(request, calls):
    if (request.command, request.path) != ("GET", "/v1/models"):
        mock_json(request, {"error": "unknown fixture path"}, status=404)
        return
    authenticated = (request.headers.get("Authorization") == f"Bearer {PROVIDER_KEY}"
                     and request.headers.get("x-api-key") == PROVIDER_KEY)
    calls.append(authenticated)
    if not authenticated:
        mock_json(request, {"error": "fixture auth required"}, status=401)
        return
    mock_json(request, {"data": [{"id": "live-only", "display_name": "Fixture live"}]})


def check_provider_create(ctx, origin):
    config = provider_config("acceptance-line", origin + "/v1")
    path = ctx.state / "providers.json"
    denied = ctx.http("POST", PROVIDERS, config, auth=False, headers={"Host": REMOTE_HOST})
    ctx.require(denied.status == 403 and json.loads(path.read_bytes())["providers"] == [],
                "an unauthorized remote write adds no provider record")

    ident = create_provider(ctx, config)
    stored = json.loads(path.read_bytes())
    ctx.require(stored["version"] == 77 and len(stored["providers"]) == 1
                and quote(stored["providers"][0]["id"], safe="") == ident,
                "the create preserves the legacy provider document envelope")
    return ident


def check_provider_model_and_update(ctx, ident, calls):
    response = json_response(ctx, "GET", f"{PROVIDERS}/{ident}/models?refresh=1")
    ctx.require(response["source"] == "live" and response["cached"] is False
                and response["models"] == [{"model": "live-only", "label": "Fixture live"}]
                and calls == [True],
                "the live model came from one authenticated upstream request")
    updated = json_response(ctx, "PATCH", f"{PROVIDERS}/claude/{ident}", {"name": "changed-line"})
    ctx.require(updated["ok"] is True, "the provider update succeeds")
    ctx.restart()
    row = listed_provider(ctx, ident)
    ctx.require(row["name"] == "changed-line" and row["model"] == CONFIGURED_MODEL,
                "the updated name and configured model persist across gateway restart")


def share_credential(ctx, result):
    prefix, separator, encoded = result["code"].partition(".")
    ctx.require(result["ok"] is True and prefix == "mcrelay1" and separator and encoded,
                "the share API returns a product relay code")
    payload = base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)).decode("utf-8")
    data = json.loads(payload)
    credential = data["authToken"]
    ctx.require(isinstance(credential, str) and credential.startswith("mcr1.")
                and credential != PROVIDER_KEY and PROVIDER_KEY not in payload
                and PROVIDER_KEY not in json.dumps(result["share"]),
                "the share credential differs from the original provider key")
    ctx.require(not {"tokenHash", "tokenSalt", "credentialSealed"} & result["share"].keys(),
                "the public share excludes private verifier and storage fields")
    return credential


def create_share(ctx, ident):
    created = json_response(ctx, "POST", f"{PROVIDERS}/claude/{ident}/relay-share", {
        "publicBaseUrl": "http://" + REMOTE_HOST, "token": SHARE_SECRET, "mode": "proxy",
    })
    share_id = created["share"]["id"]
    ctx.require(isinstance(share_id, str) and bool(share_id), "the scoped share has an ID")
    return share_id, share_credential(ctx, created)


def denied_relay_get(ctx, path, headers):
    response = ctx.http("GET", path, auth=False, headers=headers)
    location = next((value for key, value in response.headers.items() if key.lower() == "location"), "")
    ctx.require(response.status == 302 and urlsplit(location).path == "/login",
                "an unadmitted remote GET is redirected to login")


def check_share_lifecycle(ctx, ident):
    share_id, credential = create_share(ctx, ident)
    path = f"{SHARES}/{quote(share_id, safe='')}"
    copied = json_response(ctx, "GET", path + "/code")
    ctx.require(share_credential(ctx, copied) == credential, "copying the share returns the same credential")
    headers = {"Host": REMOTE_HOST, "Authorization": f"Bearer {credential}"}
    denied_relay_get(ctx, "/claude-proxy/wrong-id/remote/models", headers)
    models_path = f"/claude-proxy/{ident}/remote/models"
    remote = json_response(ctx, "GET", models_path, headers=headers, auth=False)
    ctx.require(remote["ok"] is True and remote["models"] == [CONFIGURED_MODEL],
                "only the addressed provider is accessible using the share credential")

    shares_path = SHARES + "?" + urlencode({"appType": "claude", "providerId": ident})
    shares = json_response(ctx, "GET", shares_path)["shares"]
    ctx.require(len(shares) == 1 and shares[0]["id"] == share_id and shares[0]["accessCount"] == 1,
                "only the successful scoped request increments access count")
    revoked = json_response(ctx, "DELETE", path)
    ctx.require(revoked["ok"] is True and revoked["share"]["id"] == share_id,
                "the share is revoked through the admin route")
    ctx.restart()
    denied_relay_get(ctx, models_path, headers)
    gone = json_response(ctx, "GET", path + "/code", status=410)
    ctx.require(gone["code"] == "revoked", "the revoked credential cannot be copied after restart")
    shares = json_response(ctx, "GET", shares_path)["shares"]
    ctx.require(len(shares) == 1 and shares[0]["id"] == share_id and bool(shares[0]["revokedAt"])
                and shares[0]["accessCount"] == 1, "revocation and access count persist across restart")


def lender_handler(request, state, calls):
    url = urlsplit(request.path)
    target = (request.command, url.path)
    if url.scheme != "http" or url.netloc != LENDER_HOST or target not in (LENDER_MODELS, LENDER_QUOTA):
        mock_json(request, {"error": "unknown proxy fixture target"}, status=404)
        return
    calls.append(target)
    if request.headers.get("Authorization") != f"Bearer {LENDER_KEY}":
        mock_json(request, {"error": "fixture bearer required"}, status=401)
        return
    if target == LENDER_QUOTA:
        mock_json(request, {"ok": True, "dto": {
            "kind": "balance", "available": True, "total": state["total"], "currency": "USD",
            "source": "fixture",
        }})
    elif state["models_ok"]:
        mock_json(request, {"ok": True, "appType": "claude", "models": [REMOTE_MODEL],
                            "preferredModel": REMOTE_MODEL, "revision": "fixture-r1"})
    else:
        mock_json(request, {"ok": False, "reason": "fixture catalogue failure"}, status=502)


def check_remote_quota(ctx, state, calls):
    ident = create_provider(ctx, provider_config("lender-line", f"http://{LENDER_HOST}{LENDER_PATH}",
                                                  token=LENDER_KEY))
    path = f"{PROVIDERS}/claude/{ident}"
    before = calls.count(LENDER_MODELS)
    sync = ctx.http("POST", path + "/relay-models/sync", {}, timeout=20)
    synced = sync.json()
    if (sync.status, synced.get("reason")) == (502, "relay_models_unavailable") and not calls:
        ctx.block("the outbound relay catalog could not reach the configured loopback HTTP proxy")
    ctx.require(sync.status == 200 and synced["ok"] is True and synced["models"] == [REMOTE_MODEL]
                and synced["revision"] == "fixture-r1" and calls.count(LENDER_MODELS) == before + 1,
                "relay model sync fetched the actual authenticated lender catalog")
    ctx.require(REMOTE_MODEL in listed_provider(ctx, ident)["modelOptions"],
                "the lender catalog is projected from the saved provider configuration")

    state["models_ok"] = False
    before = calls.count(LENDER_MODELS)
    failed = json_response(ctx, "POST", path + "/relay-models/sync", {}, status=502)
    ctx.require(failed["ok"] is False and failed["reason"] == "remote_http_502"
                and calls.count(LENDER_MODELS) == before + 1,
                "relay sync surfaces the lender's actual failure response")
    ctx.require(REMOTE_MODEL in listed_provider(ctx, ident)["modelOptions"],
                "a failed sync preserves the previous lender catalog")
    state["models_ok"] = True

    balance_path = path + "/balance"
    before = calls.count(LENDER_QUOTA)
    first = json_response(ctx, "GET", balance_path, timeout=25)
    ctx.require(first["ok"] is True and first["strategy"] == "relay-quota"
                and first["dto"]["total"] == 42.5 and calls.count(LENDER_QUOTA) == before + 1,
                "the initial quota uses one authenticated POST to the lender")
    state["total"] = 7.25
    latest = json_response(ctx, "GET", balance_path, timeout=25)
    ctx.require(latest["ok"] is True and latest["strategy"] == "relay-quota"
                and latest["dto"]["total"] == 7.25 and latest["bar"]["text"] != first["bar"]["text"]
                and calls.count(LENDER_QUOTA) == before + 2,
                "refresh fetches the changed balance and updates its display")

    ctx.restart()
    cached = json_response(ctx, "GET", balance_path + "?cached=1")
    ctx.require(cached["ok"] is True and cached["cached"] is True and cached["dto"]["kind"] == "balance"
                and bool(latest["bar"]["text"]) and cached["bar"]["text"].startswith(latest["bar"]["text"])
                and cached["fetchedAt"] == latest["fetchedAt"] and calls.count(LENDER_QUOTA) == before + 2,
                "restart reads the last balance observation without querying the lender again")


def inference_handler(request, calls):
    if request.command != "POST" or urlsplit(request.path).path != "/v1/messages":
        mock_json(request, {"error": "unknown inference fixture path"}, status=404)
        return
    body = json.loads(request.rfile.read(int(request.headers["Content-Length"])))
    calls.append((request.headers.get("Authorization"), body))
    if calls[-1][0] != f"Bearer {PROVIDER_KEY}":
        mock_json(request, {"error": "fixture bearer required"}, status=401)
        return
    payload = json.dumps({
        "id": "fixture-message", "type": "message", "role": "assistant", "model": CONFIGURED_MODEL,
        "content": [{"type": "text", "text": "fixture answer"}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 4},
    }).encode("utf-8")
    request.send_response(200)
    request.send_header("Content-Type", "application/json")
    request.send_header("Content-Length", str(len(payload)))
    request.send_header("anthropic-ratelimit-unified-7d-utilization", "0.6")
    request.send_header("anthropic-ratelimit-unified-7d-reset", "1900000000")
    request.end_headers()
    request.wfile.write(payload)


def check_inference(ctx, origin, calls, *, shared):
    ident = create_provider(ctx, provider_config("inference-line", origin))
    segment = "remote" if shared else "aux"
    path = f"/claude-proxy/{ident}/{segment}/v1/messages"
    prompt = {"model": CONFIGURED_MODEL, "max_tokens": 16,
              "messages": [{"role": "user", "content": "fixture request"}]}
    if shared:
        share_id, key = create_share(ctx, ident)
        before = len(calls)
        denied = ctx.http("POST", path, prompt, auth=False, headers={
            "Host": REMOTE_HOST, "x-api-key": f"mcr1.{share_id}.incorrect",
            "anthropic-version": "2023-06-01",
        })
        ctx.require(denied.status == 403 and len(calls) == before,
                    "invalid share credentials do not reach the inference fixture")
    else:
        key = "fixture-client"
    before = len(calls)
    headers = {"x-api-key": key, "anthropic-version": "2023-06-01"}
    if shared:
        headers["Host"] = REMOTE_HOST
    response = json_response(ctx, "POST", path, prompt, auth=not shared, headers=headers)
    ctx.require(response["content"][0]["text"] == "fixture answer" and len(calls) == before + 1,
                "the real inference path returns one response from the loopback upstream")
    auth, sent = calls[-1]
    ctx.require(auth == f"Bearer {PROVIDER_KEY}" and sent["messages"] == prompt["messages"],
                "the gateway forwards the prompt using the configured upstream credential")
    if shared:
        def weekly_balance():
            limits = json_response(ctx, "GET", PROVIDERS + "/limit-history?" + urlencode({"id": ident}))
            series = limits["providers"].get("claude:" + ident, {}).get("series", {})
            return series.get("1wk", {}).get("last") == 40

        ctx.wait(weekly_balance, "relay inference header persisted as 40% weekly allowance remaining")


def run(ctx):
    live_calls, lender_calls, inference_calls = [], [], []
    lender_state = {"total": 42.5, "models_ok": True}
    write_json(ctx.state / "providers.json", {"providers": [], "version": 77})
    with ExitStack() as fixtures:
        origin = fixtures.enter_context(ctx.fixture(lambda req: live_catalog_handler(req, live_calls)))
        proxy = fixtures.enter_context(ctx.fixture(lambda req: lender_handler(req, lender_state, lender_calls)))
        inference = fixtures.enter_context(ctx.fixture(lambda req: inference_handler(req, inference_calls)))
        ctx.gateway(env={"http_proxy": proxy, "no_proxy": "127.0.0.1,localhost"})
        ident = None
        with ctx.case(WRITE_COVERAGE):
            ident = check_provider_create(ctx, origin)
            check_provider_model_and_update(ctx, ident, live_calls)
        with ctx.case(RELAY_COVERAGE):
            if ident is None:
                ctx.block("the share lifecycle requires the saved provider from the write case")
            check_share_lifecycle(ctx, ident)
        with ctx.case("relay-models-and-balance", covers=[RELAY_COVERAGE]):
            check_remote_quota(ctx, lender_state, lender_calls)
        with ctx.case("ordinary-inference-forwarding", covers=[WRITE_COVERAGE]):
            check_inference(ctx, inference, inference_calls, shared=False)
        with ctx.case("relay-inference-forwarding", covers=[RELAY_COVERAGE]):
            check_inference(ctx, inference, inference_calls, shared=True)
