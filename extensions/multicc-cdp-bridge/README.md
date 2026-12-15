# MultiCC CDP Bridge (MV3 Extension)

A lightweight, zero-build Manifest V3 Chrome extension that bridges Chrome's `chrome.debugger` API to your local `multicc-cdpd` gateway over `ws://127.0.0.1:<port>/bridge/<token>`.

Use this when you cannot or do not want to enable `chrome://inspect/#remote-debugging` (or when Chrome 136+ blocks `--remote-debugging-port` on your default profile).

## 3-Step Install

1. **Load the extension in Chrome**
   - Open `chrome://extensions`
   - Turn on **Developer mode** (top right)
   - Click **Load unpacked** and select this directory (`extensions/multicc-cdp-bridge`)

2. **Get your local port and token**
   - Ensure `multicc-cdpd` is running, then run:
     ```bash
     multicc-cdpd status
     ```
     (or read `~/.multicc/cdpd/endpoint.json`)
   - Copy the `port` and `token` (or the full `bridgeEndpoint` URL `ws://127.0.0.1:<port>/bridge/<token>`).

3. **Connect**
   - Click the **MultiCC CDP Bridge** extension icon in Chrome's toolbar
   - Paste the `port` and `token` (pasting the full `bridgeEndpoint` URL into the Token box auto-fills both)
   - Click **Connect** — the badge turns green (`ON`)

## Verify

```bash
multicc-cdpd discover
multicc-cdpd cdp '{"method":"Target.getTargets"}' --active-port extension
# Or use --active-port auto (uses native DevToolsActivePort if reachable, otherwise falls back to extension)
multicc-cdpd endpoint --active-port auto
```
