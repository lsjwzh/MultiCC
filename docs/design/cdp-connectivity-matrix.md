# `multicc-cdpd` Connectivity, Auto-Connect & MV3 Bridge Compatibility Matrix

- **Status**: Active Specification (Protocol v2)
- **Date**: 2026-12-15
- **Source of Truth**:
  - Gateway Daemon: `native/cdpd/src/paths.rs`, `native/cdpd/src/front.rs`, `native/cdpd/src/pool.rs`, `native/cdpd/src/daemon.rs`, `native/cdpd/src/upstream.rs`, `native/cdpd/src/approve.rs`, `native/cdpd/src/main.rs`
  - MV3 Extension Bridge: `extensions/multicc-cdp-bridge/manifest.json`, `extensions/multicc-cdp-bridge/background.js`, `extensions/multicc-cdp-bridge/README.md`
  - Browser Skill / CLI: `skills/multicc-browser/SKILL.md` (`mbrowser`)

---

## 1. Transport Inventory

`multicc-cdpd` (protocol version `2`, capabilities `chrome-auto-discover-v1`, `extension-bridge-v1`, plus `browser-control-pipe-v1` on Unix) multiplexes local CDP clients (Playwright, Puppeteer, `mbrowser`, `chrome-devtools-mcp`, custom WebSocket scripts) over a single long-lived upstream browser connection so users are not bombarded with repeated Chrome approval dialogs.

### 1.1 Native `DevToolsActivePort` (Default & Channel Profiles)
- **Legacy launch-flag mode (Chrome ≤135)**: Launching Chrome with `--remote-debugging-port=<PORT>` writes `DevToolsActivePort` and exposes HTTP `/json/version` + WebSocket `/devtools/browser/<id>`.
- **Native runtime auto-connect (Chrome 144+ Beta / 146+ Stable)**: Because Chrome 136+ blocks `--remote-debugging-port` on the default user data directory, users enable remote debugging at runtime via `chrome://inspect/#remote-debugging`. Chrome writes `DevToolsActivePort` into the user data directory, does **not** answer HTTP `/json/version`, and prompts per new WebSocket connection — making `DevToolsActivePort` the sole discovery source and `multicc-cdpd` connection pooling essential.
- **Supported `DevToolsActivePort` Formats (`paths.rs::parse_active_port_endpoint`)**:
  1. Standard two-line: `PORT\n/devtools/browser/<id>` (defaults host to `127.0.0.1`)
  2. Host + port two-line: `HOST:PORT\n/devtools/browser/<id>` (supports `localhost:PORT`, `127.0.0.1:PORT`, `[::1]:PORT`)
  3. Full WebSocket URL on line 1 or line 2: `ws://HOST:PORT/devtools/browser/<id>` (or `wss://`)

### 1.2 Multi-Channel Discovery (`multicc-cdpd discover` & `--active-port`)
`paths.rs::CHROME_CHANNELS` defines the canonical scan order used by `multicc-cdpd discover` and `activePort=auto`:

| Priority | Canonical Channel | Accepted Aliases | macOS Path (under `$HOME`) | Windows Path (under `%LOCALAPPDATA%`) | Linux Path (under `$HOME`) |
|---|---|---|---|---|---|
| 1 | `default` | `default`, `chrome`, `chrome-stable` | `Library/Application Support/Google/Chrome/DevToolsActivePort` | `Google\Chrome\User Data\DevToolsActivePort` | `.config/google-chrome/DevToolsActivePort` |
| 2 | `chrome-beta` | `chrome-beta`, `beta` | `Library/Application Support/Google/Chrome Beta/DevToolsActivePort` | `Google\Chrome Beta\User Data\DevToolsActivePort` | `.config/google-chrome-beta/DevToolsActivePort` |
| 3 | `chrome-canary` | `chrome-canary`, `canary`, `chrome-unstable`, `chrome-sxs` | `Library/Application Support/Google/Chrome Canary/DevToolsActivePort` | `Google\Chrome SxS\User Data\DevToolsActivePort` | `.config/google-chrome-unstable/DevToolsActivePort` |
| 4 | `chromium` | `chromium` | `Library/Application Support/Chromium/DevToolsActivePort` | `Chromium\User Data\DevToolsActivePort` | `.config/chromium/DevToolsActivePort` |
| 5 | `edge` | `edge`, `msedge`, `microsoft-edge` | `Library/Application Support/Microsoft Edge/DevToolsActivePort` | `Microsoft\Edge\User Data\DevToolsActivePort` | `.config/microsoft-edge/DevToolsActivePort` |

Additional `--active-port` / `?activePort=` targets:
- `auto`: Deterministic multi-channel scan with TCP loopback probe (`LOOPBACK_PROBE_TIMEOUT = 120ms`) and automatic fallback to `extension://bridge`.
- `extension` / `bridge` / `ext`: Explicitly targets the connected MV3 Chrome Extension Bridge (`EXTENSION_BRIDGE_URL = "extension://bridge"`).
- `<file-path>` or `<profile-dir>`: Reads an explicit `DevToolsActivePort` file directly (if a directory is given, appends `/DevToolsActivePort`).

### 1.3 Dedicated Isolated Profile (`mbrowser start <name>` / Isolation Plugins)
- **Dedicated profile (`mbrowser start <name>` / `-p NAME`)**: Launches Chrome with an isolated `--user-data-dir` (not the default profile), so `--remote-debugging-port` remains permitted even on Chrome 136+, writes its own `DevToolsActivePort`, and does not trigger Chrome's runtime remote-debugging consent modal.
- **Browser-control Unix pipe (`pipe://<abs-socket-path>`, Unix only)**: Used by MultiCC's browser isolation plugins (`iso:<id>`). Connects directly over a private, current-user-owned (`0600`/`0700`) local Unix domain socket without TCP ports or consent popups.

### 1.4 MV3 Chrome Extension Bridge (`extensions/multicc-cdp-bridge/`)
- **Zero-build Manifest V3 extension** (`manifest_version: 3`, version `0.1.0`, permissions: `debugger`, `tabs`, `storage`, `alarms`).
- **Transport**: Connects outbound from `background.js` (service worker) to `ws://127.0.0.1:<port>/bridge/<token>?client=multicc-cdp-bridge&version=<v>&browser=<prod>&extensionId=<id>`.
- **Gateway Registration**: `front.rs` upgrades the WebSocket and calls `Pool::register_bridge(...)`, registering the upstream under `extension://bridge` (`activePort=extension`). If a previous bridge socket exists, it is atomically replaced with a higher `generation` and receives `Cmd::UpstreamClosed("replaced by a newer extension bridge connection")`.
- **CDP Dispatch**:
  - Browser-level commands handled directly via `chrome.tabs` / `chrome.debugger`: `Browser.getVersion`, `Target.setDiscoverTargets`, `Target.getTargets` (synthesizes `tab-<tabId>` target IDs), `Target.createTarget`, `Target.closeTarget`, `Target.activateTarget`, `Target.attachToTarget` (calls `chrome.debugger.attach({ tabId }, "1.3")` and issues `ext-<tabId>-<seq>` session IDs), `Target.detachFromTarget`.
  - Returns JSON-RPC `-32601` for `Target.attachToBrowserTarget`, signaling `multicc-cdpd` to run in shared lane mode while retaining per-session event isolation and target leasing.
  - Session-scoped CDP frames forward to `chrome.debugger.sendCommand({ tabId }, method, params)` and stream `chrome.debugger.onEvent`, `chrome.debugger.onDetach`, and `chrome.tabs.onRemoved` back as `Target.detachedFromTarget`.
- **Lifecycle**: Keeps the MV3 service worker alive via a `0.5`-minute `chrome.alarms` keepalive (`multicc-bridge-keepalive`) plus a 20-second `chrome.runtime.getPlatformInfo()` interval; reconnects with exponential backoff (`1s` → `30s`) when `autoConnect` is enabled; runs `detachAllTabs()` (`chrome.debugger.detach`) on socket close or user disconnect.

---

## 2. Compatibility Matrix

### Table 1: Chrome Version × Profile Type × Transport

| Chrome / Chromium Version | Profile Type | Native `--remote-debugging-port` | Native `chrome://inspect/#remote-debugging` (`DevToolsActivePort`) | MV3 Extension Bridge (`/bridge/<token>`) | Recommended Mode |
|---|---|---|---|---|---|
| **Chrome ≤135** | Default Profile | Supported | Not available | Supported | Native `DevToolsActivePort` (`auto` / `default`) or MV3 Bridge |
| **Chrome 136–143** | Default Profile | **Blocked** (Chrome ignores flag on default `--user-data-dir`) | Not available | **Supported** (no restart, no approval modal) | **MV3 Extension Bridge** (`activePort=auto` or `extension`), or dedicated profile (`mbrowser start <name>`) |
| **Chrome 144–145** | Default Profile (Beta / Dev) | **Blocked** | **Supported** (runtime toggle writes `DevToolsActivePort`; prompts per WS) | **Supported** | `activePort=auto` (prefers native `DevToolsActivePort` via `chrome-beta`, falls back to MV3 Bridge) |
| **Chrome 146+** | Default Profile (Stable) | **Blocked** | **Supported** (GA native auto-connect; `/json/version` disabled; prompts per WS) | **Supported** | `activePort=auto` (prefers native `DevToolsActivePort`, pooled by `multicc-cdpd`; MV3 Bridge as zero-prompt fallback) |
| **Any Version (≤135 through 146+)** | Dedicated `--user-data-dir` (`mbrowser start <name>`) | **Supported** (no consent prompt) | Optional | Supported (if extension loaded in profile) | Dedicated `DevToolsActivePort` via `mbrowser -p <name>` (or `pipe://` for isolation plugin instances) |

### Table 2: OS × Browser Channel × Supported Modes & Platform Caveats

| OS / Environment | Supported Browser Channels (`discover` / `auto`) | Local IPC Transport | Supported CDP Modes | Platform-Specific Caveats |
|---|---|---|---|---|
| **macOS 11–12 (Legacy)** | `default`, `chrome-beta`, `chrome-canary`, `chromium`, `edge` | Unix domain socket `~/.multicc/cdpd/cdp.sock` (`sun_path` limit: **103 bytes**) | Dedicated profile, MV3 Bridge, Native `DevToolsActivePort` (within OS-supported Chrome ≤138 / ≤150 or Chrome for Testing `mac-x64` via Rosetta) | Chrome 139+/151+ drop macOS 11/12 support; use compatible Chromium/Chrome for Testing build. First-run dedicated profiles may trigger a macOS "Chrome Safe Storage" Keychain dialog (must be answered in GUI; `--mock-keychain` only allowed for fresh `--blank` profiles). |
| **macOS 13–15 (Transitional / Current)** | All 5 channels (`default`, `chrome-beta`, `chrome-canary`, `chromium`, `edge`) | Unix domain socket `~/.multicc/cdpd/cdp.sock` (`0700` dir, `0600` lock/endpoint, `flock`) | All modes: Native auto-connect, Dedicated profile, `pipe://` isolation socket, MV3 Bridge | Chrome asks `"Allow remote debugging?"` **once per WebSocket connection**; `multicc-cdpd` stays resident and multiplexes local callers onto one approved upstream. Since protocol 3 the **MultiCC Agent** clicks the approval (`approve-cdp-dialog` over `agent.sock`) — `multicc-cdpd` never calls `osascript`/System Events itself, so the accessibility grant stays on the Agent app instead of being attributed to `multicc-gateway`. Set `MULTICC_CDP_AUTO_APPROVE=0` to click manually once per pooled upstream (approval is skipped for `pipe://` and `extension://` upstreams). |
| **Windows 10–11** | All 5 channels (`%LOCALAPPDATA%\Google\Chrome\User Data\DevToolsActivePort`, `Chrome SxS`, `Edge`, etc.) | Per-user Named Pipe `\\.\pipe\multicc-cdpd-<sanitized_user>` (`first_pipe_instance` single-instance lock) | Native auto-connect, Dedicated profile, MV3 Bridge (`pipe://` Unix socket not supported on Windows) | `approve.rs` is a no-op on Windows (`spawn` returns `None`) — user must manually click **Allow** once per `multicc-cdpd` upstream connection when using native `chrome://inspect/#remote-debugging`, or use the MV3 Extension Bridge for zero-modal operation. |
| **Linux (X11)** | All 5 channels (`~/.config/google-chrome*`, `chromium`, `microsoft-edge`) | Unix domain socket `~/.multicc/cdpd/cdp.sock` (`sun_path` limit: **107 bytes**) | All modes: Native auto-connect, Dedicated profile, `pipe://` isolation socket, MV3 Bridge | `approve.rs` is a no-op on Linux; native `chrome://inspect/#remote-debugging` requires manual Allow click once per pooled upstream. Snap/Flatpak Chromium installs store `DevToolsActivePort` under sandboxed paths — pass the explicit path to `--active-port <path>` or use MV3 Bridge. |
| **Linux (Wayland)** | All 5 channels (same XDG config paths) | Unix domain socket `~/.multicc/cdpd/cdp.sock` (`sun_path` limit: **107 bytes**) | All modes: Native auto-connect, Dedicated profile, `pipe://` isolation socket, MV3 Bridge | Pure CDP over WebSocket/MV3 Bridge works identically under Wayland (no X11 dependency). Same Snap/Flatpak path note and manual Allow dialog caveat as X11; avoid relying on OS-level window-focus automation. |

---

## 3. Deterministic Fallback Decision Flow

Target resolution in `native/cdpd/src/pool.rs` (`resolve_url_with_bridge` & `resolve_auto_candidates`) and `native/cdpd/src/daemon.rs` (`build_discover_report`) is strictly deterministic:

```mermaid
flowchart TD
    A["Client Request (wsUrl or activePort)"] --> B{"wsUrl provided?"}
    B -- Yes --> C["validate(wsUrl, allow_remote)"]
    C --> D["Connect / Reuse Upstream Actor"]

    B -- No --> E{"activePort spec"}
    E -- "extension | bridge | ext" --> F["Resolve to extension://bridge"]
    F --> G{"Bridge connected in Pool?"}
    G -- Yes --> D
    G -- No --> H["Fail: chrome_unavailable (guide to load extensions/multicc-cdp-bridge)"]

    E -- "auto" --> I["Scan CHROME_CHANNELS in order: default -> chrome-beta -> chrome-canary -> chromium -> edge"]
    I --> J{"DevToolsActivePort exists & valid?"}
    J -- No --> K["Record missing/invalid & try next channel"]
    J -- Yes --> L["TCP loopback probe (120ms timeout)"]
    L -- Reachable --> M["Select first live ws:// URL"] --> D
    L -- Refused / Timeout --> N["Mark stale & try next channel"]
    K --> O{"More channels?"}
    N --> O
    O -- Yes --> I
    O -- No --> P{"bridge_connected == true?"}
    P -- Yes --> Q["Fallback to extension://bridge"] --> D
    P -- No --> R["Fail: chrome_unavailable (stale summary + Chrome 136+/144+ & MV3 Bridge guidance)"]

    E -- "Channel alias or file/dir path" --> S["Resolve channel path (append DevToolsActivePort if dir)"]
    S --> T["Read & parse DevToolsActivePort"]
    T -- Valid --> D
    T -- Missing/IO err --> U["Fail: chrome_unavailable (missing_active_port_diagnostic)"]
    T -- Malformed --> V["Fail: bad-request"]
```

### 3.1 Error Codes & Recovery Playbook

| Error Code | Trigger Condition | Exact Gateway Behavior | Operator / User Recovery Steps |
|---|---|---|---|
| `chrome_unavailable` | Missing/stale `DevToolsActivePort`, loopback port refused, `auto` found no live channel and no extension bridge, or explicit `activePort=extension` while disconnected | No cooldown applied (`Outcome::Unreachable`); returns actionable diagnostic citing Chrome 136+ lock, Chrome 144/146+ `chrome://inspect/#remote-debugging`, and `extensions/multicc-cdp-bridge` | 1. Run `multicc-cdpd discover` to inspect channels and `bridgeConnected`.<br>2. Either enable `chrome://inspect/#remote-debugging` (Chrome 144/146+), connect the MV3 Bridge (`extensions/multicc-cdp-bridge`), or launch a dedicated profile via `mbrowser start <name>`. |
| `chrome_rejected` | Chrome returns HTTP `401`/`403` or closes WebSocket handshake mid-approval (user clicked **Deny**) | Enters per-URL cooldown (`Outcome::Denied`): exponential backoff starting at `30s` (`MULTICC_CDP_COOLDOWN_SECS`), doubling per strike up to `600s` | Do not spin-retry (prevents dialog storms). Confirm with user, then retry once cooldown expires or pass `--force` (`force=1`). |
| `chrome_approval_timeout` | Chrome did not complete WebSocket upgrade within `180s` (`MULTICC_CDP_APPROVAL_TIMEOUT_SECS`) | Aborts `approve.rs` task (`AbortOnDrop`), fails waiting clients, enters cooldown (`Outcome::Denied`) | Ask user to click **Allow** on Chrome's `"Allow remote debugging?"` dialog, or switch to the MV3 Extension Bridge (`--active-port extension`) to avoid prompts altogether. |
| `chrome_cooldown` | New connection attempted to a URL still inside its denial/timeout backoff window without `force` | Fails immediately with `retryAfterMs` without touching Chrome (prevents repeated popups) | Wait `retryAfterMs`, pass `--force` once the user is ready to approve, or switch to `extension://bridge` / dedicated profile. |
| `bad-request` | Missing both `wsUrl` and `activePort`, non-loopback `wsUrl` (when `MULTICC_CDP_ALLOW_REMOTE!=1`), invalid `lane` name (must be 1–64 chars `[A-Za-z0-9._:-]`), malformed `DevToolsActivePort`, or invalid `pipe://` socket | Rejected at HTTP handshake (`400`) or IPC control layer before upstream dial | Fix target/query parameters; check `multicc-cdpd paths` and socket permissions (`0600`/`0700` owned by current UID for `pipe://`). |
| `endpoint-disabled` | `multicc-cdpd endpoint` called while `MULTICC_CDP_WS=0` | Refuses WebSocket endpoint query | Unset `MULTICC_CDP_WS=0` and restart `multicc-cdpd`, or use the local IPC socket (`multicc-cdpd cdp ...`). |

### 3.2 Operational Playbooks for Common Scenarios

1. **Chrome 136+ Default Profile Lock**:
   - Launching default-profile Chrome with `--remote-debugging-port` silently produces no listening port.
   - **Fix**: On Chrome 144/146+, open `chrome://inspect/#remote-debugging` and toggle remote debugging on; on Chrome 136–143 (or if preferring zero consent modals), load `extensions/multicc-cdp-bridge` unpacked at `chrome://extensions`, paste `bridgeEndpoint` from `multicc-cdpd status`, and use `--active-port auto` or `--active-port extension`.
2. **Repeated Approval Prompts**:
   - Caused by scripts opening fresh direct WebSockets to Chrome instead of routing through `multicc-cdpd`.
   - **Fix**: Obtain a pooled URL via `multicc-cdpd endpoint --active-port auto` and pass it to Playwright (`connectOverCDP`), Puppeteer (`browserWSEndpoint`), or `chrome-devtools-mcp` (`--wsEndpoint`). `Pool` enforces **single-flight dialing** (concurrent callers coalesce onto one upstream handshake) and keeps the daemon alive indefinitely while any authorized upstream is active (`watch_idle` only exits after `MULTICC_CDP_IDLE_EXIT_SECS=3600` of zero upstreams and zero active clients).
3. **Extension Disconnect / Reconnect & Clean `chrome.debugger.detach`**:
   - When the MV3 extension socket drops (`ws.onclose`) or the user clicks Disconnect, `background.js` runs `detachAllTabs()`, calling `chrome.debugger.detach({ tabId })` on every attached tab so Chrome's debugging infobar disappears cleanly.
   - If the user clicks Cancel on Chrome's debugger infobar (`chrome.debugger.onDetach`) or closes a tab (`chrome.tabs.onRemoved`), the extension removes the session mapping and notifies `multicc-cdpd` with `Target.detachedFromTarget` so target leases release immediately.
   - When `autoConnect` is enabled, `background.js` reconnects with exponential backoff (`1s` → `30s`) and `Pool::register_bridge` atomically swaps in the new generation and clears any prior cooldown.

---

## 4. Security Boundaries

`multicc-cdpd` acts as a privileged bridge to the user's authenticated browser sessions; every layer enforces strict local-only boundaries:

| Security Control | Implementation Reference | Guarantee |
|---|---|---|
| **Loopback-Only Binding** | `front.rs::bind()` (`TcpListener::bind(("127.0.0.1", port))`), `pool.rs::validate()` | Gateway WebSocket binds exclusively to `127.0.0.1` (ephemeral port or `MULTICC_CDP_WS_PORT`). Outbound relays reject non-loopback hosts (`localhost`, `[::1]`, `127.*`) unless `MULTICC_CDP_ALLOW_REMOTE=1`. |
| **Private File & IPC Permissions** | `daemon.rs::restrict_dir` (`0700`), `restrict_file` (`0600`), `lock::acquire` (`0600` + `flock`), `paths.rs::default_socket` | `~/.multicc/cdpd/` is `0700`; `endpoint.json` is written atomically via `.json.tmp` with `0600` before rename; Windows uses per-user named pipe `\\.\pipe\multicc-cdpd-<sanitized_user>` with `first_pipe_instance`. `pipe://` upstreams require an absolute Unix socket owned by `geteuid()` with `mode & 0o077 == 0`. |
| **High-Entropy Bearer Token & Constant-Time Check** | `front.rs::bind()` (`getrandom` 24 bytes → 48 hex chars), `front.rs::constant_time_eq` | Prevents local port-scanning or timing-oracle token guessing; unknown paths return HTTP `404`. |
| **Strict Route-Level `Origin` Policy** | `front.rs::handle()` & `is_allowed_bridge_origin()` | - **`/cdp/<token>`**: **Strict no-`Origin`** — any request carrying an `Origin` header is rejected with HTTP **`403`** (blocks malicious web pages from dialing `ws://127.0.0.1`).<br>- **`/bridge/<token>`**: **Strict extension allowlist** — if `Origin` is present, it MUST start with `chrome-extension://`, `edge-extension://`, or `extension://`; any web origin (`http://`, `https://`, `null`, etc.) is rejected with HTTP **`403`**. |
| **Scoped Auto-Approve Exclusion** | `approve.rs::spawn()` | Explicitly returns `None` for `pipe://` and `extension://` upstreams (and on all non-macOS OSes or when `MULTICC_CDP_AUTO_APPROVE=0`). On macOS `ws://` upstreams, requires matching both `"remote debugging"` / `"远程调试"` markers inside the same `AXSheet` subtree before clicking `"Allow"` / `"允许"`, and immediately aborts on handshake completion via `AbortOnDrop`. |
| **Daemon Environment Scrubbing** | `main.rs::spawn_detached()` | Calls `env_clear()` before spawning detached `multicc-cdpd serve`, preserving only 13 safe OS vars + `MULTICC_CDP_*` so caller API keys/secrets never leak into the long-lived daemon. |

---

## 5. Verification & Diagnostic Commands

```bash
# 1. Inspect all browser channels (exists, valid, ageSecs, stale, reachable),
#    MV3 bridge status, recommended target, and actionable diagnostics:
multicc-cdpd discover

# 2. Check running daemon state, protocol version, capabilities, active upstreams,
#    and local port/token/bridgeEndpoint for connecting the MV3 extension:
multicc-cdpd status

# 3. Print resolved socket / named-pipe, lock, log, and endpoint.json paths:
multicc-cdpd paths

# 4. Obtain a pooled ws:// endpoint for Playwright / Puppeteer / scripts
#    (auto prefers live native DevToolsActivePort, falls back to extension://bridge):
multicc-cdpd endpoint --active-port auto
multicc-cdpd endpoint --active-port extension

# 5. Execute a one-shot CDP command through the gateway (example: list tabs via MV3 bridge):
multicc-cdpd cdp '{"method":"Target.getTargets"}' --active-port extension

# 6. Run the full Rust unit & integration test suite for multicc-cdpd
#    (covers multi-channel discovery, auto fallback, Origin 403/allowlist, constant-time auth,
#    single-flight cooldown, pipe:// validation, and approve.rs exclusions):
cargo test --manifest-path native/Cargo.toml -p multicc-cdpd
```
