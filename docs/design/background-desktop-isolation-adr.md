# ADR: Background Desktop Isolation — macOS `CGVirtualDisplay` & Windows Agent Workspace / MXC

- **Status**: Accepted (Track-Split Decision — see Go/No-Go Matrix)
- **Date**: 2026-12-15
- **Components**:
  - macOS Agent: `scripts/macos-agent/VirtualDisplayBridge.h`, `scripts/macos-agent/VirtualDisplayBridge.m`, `scripts/macos-agent/LidBrightnessBridge.h`, `scripts/macos-agent/MultiCCAgentPolicy.swift`, `scripts/macos-agent/MultiCCAgent.swift`, `scripts/macos-agent/build.sh`, `skills/multicc-computer-use/scripts/mcu.sh`
  - Windows Agent: `native/desktop-agent/src/workspace.rs`, `native/desktop-agent/src/policy.rs`, `native/desktop-agent/src/main.rs`, `native/desktop-agent/src/lib.rs`, `native/desktop-agent/src/windows/mod.rs`, `native/desktop-agent/src/windows/ipc.rs`
- **Related Docs**: `docs/desktop-agent-protocol.md`, `docs/design/cdp-connectivity-matrix.md`

---

## 1. Context & Problem

MultiCC's desktop automation agents (`MultiCCAgent` on macOS, `multicc-desktop-agent` on Windows) drive GUI applications on a user's workstation. Even with cooperative guardrails, foreground GUI automation inherently collides with a human actively working at the keyboard and mouse:

1. **Why Accessibility (`AXPress`) is not enough on its own**:
   - On macOS, `MultiCCAgent.swift` prioritizes Accessibility actions (`kAXPressAction` / `AXShowMenu` via `performDetached(_:_:grace:)`) for native AppKit/SwiftUI controls, which can trigger buttons in background windows without moving the physical cursor or stealing frontmost focus.
   - However, Electron apps, Chromium/WebView surfaces, Canvas/WebGL UIs, custom cross-platform toolkits, and drag/scroll/coordinate-driven workflows frequently lack usable Accessibility actions or reject synthetic background `CGEvent.postToPid(_:)` (`pid_events`). Those paths fall back to global HID injection (`CGEvent.post(tap: .cghidEventTap)` on macOS; `SendInput` on Windows), which physically warps the shared pointer and requires foreground focus.
2. **Limits of cooperative yield guards**:
   - Both agents already implement cooperative human-priority safety controls:
     - **Physical mouse takeover yield**: `Control.mouseTakeoverThreshold = 24.0` pt on macOS (`MultiCCAgent.swift`) and `MOUSE_TAKEOVER_THRESHOLD_PX = 24.0` px via Win32 `GetCursorPos` on Windows (`native/desktop-agent/src/lib.rs`, `native/desktop-agent/src/windows/mod.rs`), halting automation with `user-takeover` until explicit `resume`.
     - **Physical `Esc` emergency stop**: synthetic events are stamped so they never spoof physical `Esc`; Windows installs a `WH_KEYBOARD_LL` hook checking `vkCode == 27 && (flags & LLKHF_INJECTED) == 0`.
     - **External policy gate**: `~/.multicc/desktop-policy.json` (overridable via `MULTICC_DESKTOP_POLICY_PATH`) enforces `allowedApps`, `blockedApps`, `blockedOps`, `yieldOnMouseMove`, and `autoOverlay`, returning `policy-blocked`.
   - These mechanisms make foreground sharing *safe*, not *invisible*: the user still sees windows pop forward or loses cursor ownership whenever pixel-level input runs.
3. **Goal of this ADR**:
   - Evaluate and document the implemented proof-of-concept (PoC) architectures for two platform-specific background isolation tracks — **Track A (macOS `CGVirtualDisplay` + `ScreenCaptureKit`)** and **Track B (Windows Agent Workspace / Microsoft Execution Containers — MXC)** — and issue explicit **Go / Conditional-Go / No-Go** engineering verdicts with strict promotion gates.

---

## 2. Track A — macOS `CGVirtualDisplay` + `ScreenCaptureKit` PoC

### 2.1 Implemented Architecture

Track A creates and captures agent-owned off-screen virtual displays directly inside `MultiCCAgent` with **zero private SDK headers** and **full universal (`arm64` + `x86_64`) macOS 11.0+ compatibility**.

```
mcu.sh vdisplay-create|list|destroy / JSON socket op
        │
        ▼
MultiCCAgent.swift (dispatch + CLI parser)
  ├─ status.features.virtualDisplay = (MCVirtualDisplaySupported() != 0)
  ├─ op: "virtual-display-create"  ─► MultiCCAgentPolicy.swift::handleVirtualDisplayCreate
  ├─ op: "virtual-display-list"    ─► MultiCCAgentPolicy.swift::handleVirtualDisplayList
  ├─ op: "virtual-display-destroy" ─► MultiCCAgentPolicy.swift::handleVirtualDisplayDestroy
  └─ op: "snap" (+ displayId)      ─► capture(_:rect:forced:displayId:)
                                        ├─ macOS 14+: ScreenCaptureKit (SCShareableContent.displays
                                        │             + SCScreenshotManager.captureImage)
                                        └─ macOS 11+: CGDisplayCreateImage(targetId)
                                                      └─ fallback: /usr/sbin/screencapture -x -D <idx>
        │ (via LidBrightnessBridge.h -> #include "VirtualDisplayBridge.h")
        ▼
VirtualDisplayBridge.m (ObjC runtime reflection, -fobjc-arc, -target $arch-apple-macos11.0)
  └─ NSClassFromString + respondsToSelector: + typed objc_msgSend casts
     against CoreGraphics CGVirtualDisplay{Descriptor,,Settings,Mode}
```

#### Key Implementation Details
- **Zero-Header Runtime Reflection (`scripts/macos-agent/VirtualDisplayBridge.m`)**:
  - Dynamically resolves four CoreGraphics runtime classes via `NSClassFromString`:
    - `CGVirtualDisplayDescriptor`
    - `CGVirtualDisplay`
    - `CGVirtualDisplaySettings`
    - `CGVirtualDisplayMode`
  - Every selector (`setName:`, `setMaxPixelsWide:`, `setMaxPixelsHigh:`, `setSizeInMillimeters:`, `setVendorID:`, `setProductID:`, `setSerialNum:`, `setQueue:`, `setRedPrimary:`, `setGreenPrimary:`, `setBluePrimary:`, `setWhitePoint:`, `initWithDescriptor:`, `initWithWidth:height:refreshRate:`, `setHiDPI:`, `setModes:`, `applySettings:`, `displayID`) is guarded by `respondsToSelector:` / `instancesRespondToSelector:` and called through exact typed `objc_msgSend` function-pointer casts (safe for `arm64` ABI).
  - Descriptor defaults: `width` clamped `320..=7680` (default `1440`), `height` clamped `240..=4320` (default `900`), `ppi` clamped `72..=400` (default `144`), `hiDPI = (ppi >= 144)` (doubles `maxPixelsWide`/`maxPixelsHigh`), `vendorID = 0x4D43`, `productID = 0x0001`, incrementing `serialNum`, standard sRGB primaries (`0.64,0.33` / `0.30,0.60` / `0.15,0.06` / D65 `0.3127,0.3290`), `60.0` Hz refresh mode, serial dispatch queue `com.multicc.agent.virtual-display`.
  - Owned instances are retained in a synchronized `NSMutableArray<MCVirtualDisplayEntry *>`; dropping an entry releases the `CGVirtualDisplay` object and tears down the display.
- **C ABI Surface (`scripts/macos-agent/VirtualDisplayBridge.h`)**:
  - `MCVirtualDisplayInfo { uint32_t displayId; int32_t width; int32_t height; int32_t ppi; char name[128]; }`
  - `int MCVirtualDisplaySupported(void)` — returns `1` if all four runtime classes exist, else `0`.
  - `int MCVirtualDisplayCreate(int32_t width, int32_t height, int32_t ppi, const char *name, MCVirtualDisplayInfo *outInfo)` — returns `0` on success, `-1` if unsupported (`error: "unsupported"`), `-2` if allocation/mode apply/exception fails (`error: "virtual-display-create-failed"`).
  - `int MCVirtualDisplayList(MCVirtualDisplayInfo *outList, int maxCount)` — copies up to `maxCount` (Swift allocates 16) agent-owned virtual displays; `handleVirtualDisplayList()` cross-references them with `CGGetActiveDisplayList(32, ...)` to report both `virtualDisplays` and all active `displays` (with `bounds`, `isMain`, `isVirtual`).
  - `int MCVirtualDisplayDestroy(uint32_t displayId)` — destroys matching `displayId` (`> 0`) or all agent-owned virtual displays (`0`), returning destroyed count.
- **Display-Targeted Capture (`scripts/macos-agent/MultiCCAgent.swift`)**:
  - `snap` accepts optional integer `displayId` (`> 0`).
  - On macOS 14+ (`#available(macOS 14.0, *)`, weak-linked `-weak_framework ScreenCaptureKit` in `build.sh`): `captureWithScreenCaptureKit` queries `SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true)`, matches `displays.first(where: { $0.displayID == targetId })`, computes Retina scale via `CGDisplayCopyDisplayMode`, and invokes `SCScreenshotManager.captureImage`.
  - On macOS 11–13 (or fallback): `captureWithTool` calls `CGDisplayCreateImage(targetId[, rect:])`, falling back to `/usr/sbin/screencapture -x -D <1-based index>` using `CGGetActiveDisplayList`.
- **Build & CLI Wiring**:
  - `scripts/macos-agent/build.sh` compiles `VirtualDisplayBridge.m` with `xcrun clang -O2 -fobjc-arc -target "$arch-apple-macos11.0"` and links it alongside `MultiCCAgent.swift`, `MultiCCAgentPolicy.swift`, and other Swift units with `-import-objc-header "$HERE/LidBrightnessBridge.h"` (which `#include`s `"VirtualDisplayBridge.h"`).
  - `skills/multicc-computer-use/scripts/mcu.sh` exposes `vdisplay-create`, `vdisplay-list`, and `vdisplay-destroy` (all gated by `agent_only`).

### 2.2 Known Technical Constraints & Risks

| Risk Area | Technical Reality | Severity |
|---|---|---|
| **Private CoreGraphics SPI Stability** | `CGVirtualDisplay*` is an undocumented CoreGraphics SPI. Apple can rename classes/selectors or restrict entitlements in future macOS releases. Because `VirtualDisplayBridge.m` uses pure reflection + `@try/@catch`, breakage degrades cleanly to `rc = -1/-2` (`unsupported` / `virtual-display-create-failed`) without crashing the agent, but cannot guarantee forward binary longevity. | Medium |
| **Chromium / Electron Input Rejection** | Even when an app window sits on an off-screen `CGVirtualDisplay`, Chromium/Electron drops or ignores untrusted background `CGEventPostToPid` (`pid_events`) for many DOM/Canvas interactions. Falling back to `.cghidEventTap` moves the *single shared macOS cursor* across display coordinates and disrupts the user's active mouse/focus. | **High** |
| **No Security / TCC Isolation** | A `CGVirtualDisplay` shares the exact same WindowServer session, UID, TCC grants (Accessibility, Screen Recording, Full Disk Access), Keychain, and filesystem (`~/.ssh`, browser profiles) as the human user. It provides **visual workspace separation only**, not containment. | **High** |
| **Abnormal Exit Window Migration UX** | Because `CGVirtualDisplay` lifetime is bound to strong ObjC references inside `MultiCCAgent`, an agent crash, `SIGKILL`, or update restart immediately destroys the virtual display. WindowServer then dumps all hosted windows onto the user's primary physical display, stealing focus and cluttering the desktop. | Medium |
| **Extended-Desktop Cursor Bleed** | macOS attaches virtual displays to the unified extended display space; the user's physical mouse can accidentally cross an edge into an invisible off-screen display unless carefully positioned or managed. | Low–Medium |

#### Comparison: `CGVirtualDisplay` vs. Apple Silicon Lightweight VMs (`Lume` / `Tart`)

| Dimension | `CGVirtualDisplay` + `ScreenCaptureKit` (In-Host) | Lightweight macOS VM (`Lume` / `Tart` via `Virtualization.framework`) |
|---|---|---|
| **API Stability** | Private CoreGraphics SPI (reflection-guarded) | Public Apple `Virtualization.framework` |
| **Cursor / Focus Isolation** | Shared WindowServer & cursor (HID events still collide) | Full independent WindowServer, cursor, and focus |
| **Chromium / Electron Input** | Background `pid_events` unreliable; HID collides with user | Native foreground HID inside guest; 100% reliable |
| **Security / TCC / FS Boundary** | None (inherits host UID, TCC, Keychain, files) | Strong VM + separate guest user/TCC/filesystem |
| **Resource Overhead** | Negligible (~few MB framebuffer, <100 ms creation) | Heavy (4–8 GB RAM, 30–60 GB disk image, seconds to boot) |
| **Host App / Auth Reuse** | Immediate access to user's installed apps & sessions | Requires provisioning apps and credentials inside guest |

### 2.3 Reproduction & PoC Verification Commands

```bash
# 1. Build universal or host-arch MultiCCAgent binary (verifies macOS 11.0 floor + reflection bridge)
scripts/macos-agent/build.sh /tmp/MultiCCAgent-poc

# 2. Verify runtime support and create an off-screen 1440x900 HiDPI virtual display
MCU=skills/multicc-computer-use/scripts/mcu.sh
$MCU vdisplay-create 1440 900 "MultiCC Virtual"
# Expected JSON: {"ok":true,"supported":true,"displayId":<ID>,"width":1440,"height":900,"ppi":144,"name":"MultiCC Virtual"}

# 3. List agent-owned virtual displays alongside active physical displays
$MCU vdisplay-list

# 4. Capture the virtual display specifically via displayId (ScreenCaptureKit on macOS 14+, CGDisplayCreateImage on 11–13)
python3 -c '
import json, os, socket, sys
sock_path = os.path.expanduser("~/Library/Application Support/MultiCC/agent.sock")
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock_path)
s.sendall((json.dumps({"op":"snap","path":"/tmp/multicc-vdisplay-poc.png","displayId":int(sys.argv[1])}) + "\n").encode())
print(s.recv(4096).decode())
' <DISPLAY_ID>

# 5. Clean up (omit DISPLAY_ID to destroy all agent-owned virtual displays)
$MCU vdisplay-destroy <DISPLAY_ID>

# 6. Non-destructive offline runtime class probe (no daemon required)
/tmp/MultiCCAgent-poc --probe-vdisplay
```

**Observed Host PoC Evidence (2026-12-15, macOS 15.3 Build 24D2059, `arm64`)**:

```json
{"activeDisplayCount":1,"arch":"arm64","classes":{"CGVirtualDisplay":true,"CGVirtualDisplayDescriptor":true,"CGVirtualDisplayMode":true,"CGVirtualDisplaySettings":true},"displays":[{"bounds":[0,0,1470,956],"displayId":1,"isMain":true}],"macOSVersion":"Version 15.3 (Build 24D2059)","nonDestructive":true,"ok":true,"supported":true}
```

### 2.4 Track A Verdict

- **Verdict — Virtual Display Lifecycle & `displayId`-Targeted Capture**: **Conditional-Go (Opt-in Experimental)**
  - Keep `virtual-display-create`, `virtual-display-list`, `virtual-display-destroy`, `mcu.sh vdisplay-*`, and `snap` `displayId` targeting shipped as opt-in experimental primitives. They compile cleanly on macOS 11+, fail gracefully on unsupported OSes, and are useful for headless rendering, multi-display visual capture, and AX-driven native workflows.
- **Verdict — Default Foreground Replacement for Arbitrary Chromium/Electron Pixel Injection**: **No-Go**
  - Do **not** auto-enable virtual displays as a default background execution layer for pixel-driven or Electron/Chromium apps. For web automation, use `multicc-cdpd` + `mbrowser` (DOM/CDP without cursor contention). For true isolated macOS GUI sandboxing, route to lightweight VMs (`Lume` / `Tart`) in a future phase.
- **Promotion Criteria**:
  1. Verified across macOS 13, 14, and 15 on both `arm64` and `x86_64` (create → move window → `snap` `displayId` → destroy without WindowServer stall).
  2. Graceful window-restoration/park behavior on agent restart so user windows are not unexpectedly scattered.
  3. Clear UX indicator in overlay/status when virtual displays are active.
- **Rollback Path**: Zero-risk rollback — feature is strictly opt-in; no background workflow enables it automatically. Removing the `case "virtual-display-*"` routes or returning `unsupported` immediately reverts with no impact on foreground `MultiCCAgent`.

---

## 3. Track B — Windows Agent Workspace & MXC (Microsoft Execution Containers) PoC

### 3.1 Implemented Architecture

Track B establishes **workspace awareness**, **declarative MXC containment manifest export**, and **hardened local policy & input guards** in `native/desktop-agent` without claiming unverified kernel-sandbox guarantees.

```
multicc-desktop-agent
  ├─ CLI: --print-mxc-policy  ──► policy::load_policy() ──► workspace::mxc_policy_manifest(&policy)
  │                               (emits MXC schemaVersion 1.0 JSON to stdout)
  └─ Daemon (\\.\pipe\multicc-agent, SDDL D:P(A;;GA;;;{sid}), reject_remote_clients)
       ├─ op: "status"        ──► status.workspace = workspace::current_workspace().to_json()
       │                          status.features.mxcPolicy = true
       ├─ External Policy     ──► policy::load_policy() (~/.multicc/desktop-policy.json
       │                          or MULTICC_DESKTOP_POLICY_PATH) -> policy-blocked
       ├─ Mouse Takeover      ──► GetCursorPos() vs MOUSE_TAKEOVER_THRESHOLD_PX (24.0) -> user-takeover
       ├─ Physical Esc Stop   ──► WH_KEYBOARD_LL (vkCode == 27 && LLKHF_INJECTED == 0)
       └─ Secure Desktop Guard──► desktop_ready() (OpenInputDesktop -> "default") & sensitive_focus()
```

#### Key Implementation Details
- **Session, Desktop & Principal Introspection (`native/desktop-agent/src/workspace.rs`)**:
  - `WorkspaceInfo` exposes `{ sessionId, desktopName, isolatedDesktop, mxcManaged, principal }`, returned verbatim under `status.workspace` in `native/desktop-agent/src/windows/mod.rs`.
  - On `#[cfg(windows)]`, `current_workspace()` queries:
    - `ProcessIdToSessionId(GetCurrentProcessId(), &mut sid)` for the Windows Terminal Services session ID.
    - `GetThreadDesktop(GetCurrentThreadId())` + `GetUserObjectInformationW(..., UOI_NAME, ...)` for the active Win32 desktop name (e.g., `"Default"` vs. an isolated desktop).
  - `detect_workspace_from_env()` evaluates:
    - `principal` from `USERNAME` / `USER` (fallback `"unknown"`).
    - `mxcManaged = true` if `MULTICC_MXC_CONTAINER` is truthy, `WINDOWS_AGENT_WORKSPACE` is truthy, or `principal` matches known low-privilege container/workspace accounts (`wdagutilityaccount*`, `containeruser*`, `agentworkspace*`, or contains `multicc-agent`).
    - `isolatedDesktop = true` if `mxcManaged` is true or `desktopName` is non-empty and not case-insensitively `"default"`.
  - On `#[cfg(not(windows))]`, `current_workspace()` safely returns `session_id = 0`, `desktop_name = "non-windows"` so unit tests and `--print-mxc-policy` run deterministically on macOS/Linux CI.
- **Declarative MXC Containment Manifest (`--print-mxc-policy`, `native/desktop-agent/src/main.rs` & `workspace.rs`)**:
  - Running `multicc-desktop-agent --print-mxc-policy` loads the active `DesktopPolicy` and prints a `schemaVersion: "1.0"` JSON policy manifest targeting `engine: "microsoft-execution-container"` / `containmentMode: "agent-workspace"`:
    - `isolation`: `requireDedicatedDesktop: true`, `childSessionBoundary: true`, `lowPrivilegePrincipal: true`, `blockSessionZero: true`, `pipeAcl: "current-user-only"`.
    - `filesystem.blockedPaths`: blocks `%USERPROFILE%\.ssh`, `%USERPROFILE%\.aws`, `%USERPROFILE%\.gnupg`, `%LOCALAPPDATA%\Microsoft\Credentials`, `%APPDATA%\Microsoft\Credentials`, Chrome `Login Data`, and Edge `Login Data`; sets `refuseSymlinkVaults: true`.
    - `inputGuards`: binds `yieldOnMouseMove` from `DesktopPolicy`, `takeoverThresholdPx: 24.0` (`MOUSE_TAKEOVER_THRESHOLD_PX`), `blockProtectedApps: true`, `blockSecureDesktop: true`, `physicalEscEmergencyStop: true`.
    - `applications` & `blockedOps`: mirrors `allowedApps`, `blockedApps`, and `blockedOps` from `desktop-policy.json`.
- **External Policy & Local IPC Hardening (`policy.rs`, `windows/ipc.rs`, `windows/mod.rs`)**:
  - `policy.rs` parses `~/.multicc/desktop-policy.json` (or `MULTICC_DESKTOP_POLICY_PATH`), normalizes `.exe` suffixes for case-insensitive matching, and returns `policy-blocked` (`policy_failure`) before dispatching guarded ops (`batch`, `type-secret`, input ops).
  - `windows/ipc.rs` rejects non-local pipe names (requires `\\.\pipe\`), enforces `first_pipe_instance(true)` + `reject_remote_clients(true)`, and applies a protected DACL via `ConvertStringSecurityDescriptorToSecurityDescriptorW` with SDDL `D:P(A;;GA;;;{sid})` (granting generic-all strictly to the current user's SID, stripping inherited ACEs and blocking `Everyone` / `Authenticated Users`).

### 3.2 Isolation Tier Comparison (Windows)

| Tier | Mechanism | Cursor & Focus Isolation | Credential / FS Isolation | Latency & Overhead | Current MultiCC Status |
|---|---|---|---|---|---|
| **Tier 1: Process Policy + Named-Pipe ACL** | `desktop-policy.json` + SDDL `D:P(A;;GA;;;{sid})` + `GetCursorPos` yield + `WH_KEYBOARD_LL` Esc | Cooperative yield only (shared primary desktop) | App/op policy gate + local-user pipe ACL; same OS user | Negligible | **Implemented** (needs real Windows CI verification of Win32 paths) |
| **Tier 2: Child Desktop Session / Windows Agent Workspace + MXC** | Dedicated Win32 desktop / Child Session (`WtsApi32` / Agent Workspace) + low-priv principal + MXC containment policy | Full separate desktop/session; no cursor collision with user's interactive desktop | Separate low-priv principal + MXC blocked paths (`%USERPROFILE%\.ssh`, Credentials, browser `Login Data`) | Low–Medium (shared OS kernel, lightweight session) | **Introspection + Manifest Export implemented**; native session spawning deferred |
| **Tier 3: WSL Container / Hyper-V MicroVM / Windows Sandbox** | Hardware-virtualized kernel boundary (WDAG / Hyper-V / WSL2) | Complete isolation (headless or RDP/WSLg virtualized display) | Strongest kernel + virtual disk + network isolation | High (GBs RAM, VM boot, separate app install) | Out of scope for `multicc-desktop-agent`; recommended for untrusted workloads |

### 3.3 Known Constraints & Unverified Windows Host Gates

1. **Real Win32 Host Verification Still Pending**:
   - The `#[cfg(windows)]` modules (`windows/ipc.rs`, `windows/mod.rs`, `windows/input.rs`, `windows/capture.rs`) and Win32 ACL tests (`pipe_acl_grants_only_the_current_user_and_prevents_second_server`, `real_pipe_server_handles_valid_and_malformed_requests`) are compiled and executed only on Windows hosts/runners. On macOS dev/CI, only cross-platform tests (`policy`, `workspace::detect_workspace_from_env`, `mxc_policy_manifest`, `Control`) run.
2. **Windows 11 26H1+ / Agent Workspace & MXC GA API Maturity**:
   - Microsoft's native Windows Agent Workspace and MXC provisioning APIs are still rolling out across Windows 11 builds. Hardcoding preview/undocumented provisioning syscalls today would introduce brittle OS-version breakage. Exporting a clean declarative manifest (`--print-mxc-policy`) lets external orchestrators/IT policies consume MultiCC's containment requirements immediately without coupling to unstable host APIs.
3. **Desktop-Scoped Hooks & `desktop_ready()` Assumption**:
   - Win32 `WH_KEYBOARD_LL` hooks and `GetCursorPos` are scoped to the desktop associated with the calling thread; inside an isolated non-default desktop, physical user `Esc` on the primary desktop will not fire the child desktop's hook — emergency stop must remain reachable via IPC (`release` / cancel) from the host MultiCC UI.
   - Notably, `desktop_ready()` in `native/desktop-agent/src/windows/mod.rs` currently requires `OpenInputDesktop` to resolve to `"default"` (to detect UAC / lock screen / Winlogon). Before enabling Tier 2 isolated-desktop execution, `desktop_ready()` must distinguish an intentional agent-owned desktop name from `Winlogon` / `Screen-saver` so it does not falsely return `screen-locked`.

### 3.4 Verification Commands

```bash
# Cross-platform unit tests (runs on macOS, Linux, Windows):
cargo test --manifest-path native/Cargo.toml -p multicc-desktop-agent

# Inspect the declarative MXC containment policy manifest:
cargo run --manifest-path native/Cargo.toml -p multicc-desktop-agent -- --print-mxc-policy

# On a real Windows host (required before promoting Tier 2):
cargo test --manifest-path native/Cargo.toml -p multicc-desktop-agent -- --nocapture
multicc-desktop-agent.exe status
```

### 3.5 Track B Verdict

- **Verdict — Workspace Introspection (`status.workspace`), External `desktop-policy.json`, & `--print-mxc-policy` Export**: **Go**
  - Ready for immediate use: zero-risk read-only introspection, deterministic policy evaluation (`policy-blocked`), and declarative MXC manifest generation.
- **Verdict — Native Child-Session / Isolated Desktop Spawning**: **Conditional-Go**
  - Blocked until: (1) real Windows 11 CI passes all `#[cfg(windows)]` pipe-ACL and input/capture conformance tests, (2) `desktop_ready()` is updated to recognize agent-owned isolated desktops without regressing UAC/Winlogon detection, and (3) host-side IPC emergency-stop covers non-default desktops.
- **Verdict — Shipping Unverified Kernel-Sandbox Promises**: **No-Go**
  - Never market or enforce Tier 2/Tier 3 kernel isolation guarantees until real Windows host conformance (Win32 DACL + MXC runtime enforcement + low-priv principal credential isolation) passes end-to-end.

---

## 4. Summary Go / No-Go Decision Table

| Track / Capability | Verdict | Owner | Primary Risk & Mitigation | Exit / Promotion Gate | Rollback Path |
|---|---|---|---|---|---|
| **Track A1**: macOS `CGVirtualDisplay` lifecycle (`virtual-display-create\|list\|destroy`) & `snap` `displayId` capture | **Conditional-Go (Opt-in Experimental)** | macOS Agent Maintainer | Private CoreGraphics SPI drift; mitigated by pure `NSClassFromString` + `respondsToSelector:` reflection returning `-1/-2` safely | Verified on macOS 13/14/15 (`arm64` + `x86_64`), graceful window recovery on exit, active virtual display UI badge | Opt-in only; disable op handlers or return `unsupported` with zero foreground regression |
| **Track A2**: macOS `CGVirtualDisplay` as default foreground replacement for Electron/Chromium pixel injection or security sandbox | **No-Go** | macOS Agent / Security Lead | Chromium drops background `pid_events`; `.cghidEventTap` still hijacks shared cursor; same UID/TCC principal | Do not promote. Use `multicc-cdpd`/`mbrowser` for web and lightweight VMs (`Lume`/`Tart`) for true macOS isolation | N/A (not enabled) |
| **Track B1**: Windows `status.workspace` introspection, `desktop-policy.json` guard, & `--print-mxc-policy` manifest export | **Go** | Windows Agent Maintainer | Misconfigured policy file; mitigated by safe default fallback (`yieldOnMouseMove: true`) and unit-tested parser | Cross-platform `cargo test -p multicc-desktop-agent` passing (already met) | Remove/empty `desktop-policy.json`; status field is additive |
| **Track B2**: Windows native child-session / dedicated desktop spawning | **Conditional-Go** | Windows Agent Maintainer | `desktop_ready()` expects `"default"`; desktop-scoped `WH_KEYBOARD_LL` hooks; Windows 11 26H1+ API churn | Real Windows CI passing pipe-ACL (`D:P(A;;GA;;;{sid})`) + input/capture suite; `desktop_ready()` isolated-desktop support; IPC emergency stop | Keep single-desktop default; feature-flag child-session spawning off |
| **Track B3**: Shipping unverified Windows kernel-sandbox / MXC runtime isolation guarantees | **No-Go** | Security & Platform Engineering | False sense of security if MXC host runtime is absent or pipe ACLs fail on real Windows | Real Windows host E2E conformance proving blocked credential paths, low-priv principal, and pipe-ACL rejection from other users | N/A (must not be promised before gate passes) |
